import { useCallback, useRef, useState } from 'react'
import { api } from '@/lib/api'
import { ask as openStream } from '@/lib/sse'
import type { AgentEvent, ChartSpec, QueryResult, RunStatus } from '@/lib/types'
import type { ApiErrorBody } from '@/i18n'

/**
 * One question's lifetime.
 *
 * The answer accumulates from `delta` events, the trace from the rest, and
 * the result and chart from `tool_finished`. All of it from the same stream
 * the server persists, so what the browser shows and what the history screen
 * later shows cannot disagree.
 */
export interface AskState {
  runId: string | null
  question: string
  answer: string
  events: AgentEvent[]
  result: QueryResult | null
  chart: ChartSpec | null
  sql: string[]
  status: RunStatus | 'idle'
  error: ApiErrorBody | null
  cost: number
  latencyMs: number
  tokensIn: number
  tokensOut: number
  steps: number
}

const EMPTY: AskState = {
  runId: null,
  question: '',
  answer: '',
  events: [],
  result: null,
  chart: null,
  sql: [],
  status: 'idle',
  error: null,
  cost: 0,
  latencyMs: 0,
  tokensIn: 0,
  tokensOut: 0,
  steps: 0,
}

export function useAsk() {
  const [state, setState] = useState<AskState>(EMPTY)
  const abort = useRef<(() => void) | null>(null)

  const send = useCallback((question: string, sourceId: string, locale: string) => {
    abort.current?.()
    setState({ ...EMPTY, question, status: 'running' })

    abort.current = openStream(
      { question, source_id: sourceId, locale },
      {
        onEvent: (event) =>
          setState((previous) => {
            const next: AskState = { ...previous, events: [...previous.events, event] }
            switch (event.type) {
              case 'started':
                next.runId = event.run_id
                break
              case 'delta':
                next.answer = previous.answer + event.text
                break
              case 'tool_finished':
                if (event.result) {
                  next.result = event.result
                  if (event.result.sql) next.sql = [...previous.sql, event.result.sql]
                }
                if (event.chart) next.chart = event.chart
                break
              case 'finished':
                next.status = event.status
                // The finished event's answer is authoritative: a dropped
                // delta would otherwise leave a truncated sentence on screen.
                if (event.answer) next.answer = event.answer
                next.cost = event.cost_usd
                next.latencyMs = event.latency_ms
                next.tokensIn = event.usage.tokens_in
                next.tokensOut = event.usage.tokens_out
                next.steps = event.steps
                if (event.error_code) {
                  next.error = {
                    code: event.error_code,
                    ...(event.error_params ? { params: event.error_params } : {}),
                  }
                }
                break
              default:
                break
            }
            return next
          }),
        onTransportError: (error) =>
          setState((previous) => ({
            ...previous,
            status: 'failed',
            error:
              error && typeof error === 'object' && 'code' in error
                ? (error as ApiErrorBody)
                : { code: 'PROVIDER_UNAVAILABLE' },
          })),
        onDone: () =>
          setState((previous) =>
            // A stream that ends without a `finished` event means the
            // connection dropped mid-answer. Saying so beats leaving a
            // spinner running forever.
            previous.status === 'running'
              ? { ...previous, status: 'failed', error: { code: 'PROVIDER_UNAVAILABLE' } }
              : previous,
          ),
      },
    )
  }, [])

  const cancel = useCallback(async () => {
    const runId = state.runId
    abort.current?.()
    abort.current = null
    setState((previous) => ({ ...previous, status: 'cancelled' }))
    // Closing the stream does not stop a model that is already generating,
    // so the server is told as well.
    if (runId) await api.cancelRun(runId).catch(() => undefined)
  }, [state.runId])

  const reset = useCallback(() => {
    abort.current?.()
    abort.current = null
    setState(EMPTY)
  }, [])

  return { state, send, cancel, reset }
}
