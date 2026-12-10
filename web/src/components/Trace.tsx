import {
  AlertCircle,
  CheckCircle2,
  Database,
  Hourglass,
  MessageSquare,
  Route,
  Search,
  Wrench,
} from 'lucide-react'
import type { ReactNode } from 'react'
import { useI18n } from '@/i18n'
import { formatCost, formatDuration, formatTokens } from '@/lib/format'
import type { AgentEvent, StepRecord } from '@/lib/types'
import { Badge } from './ui/primitives'

/**
 * What the agent did, step by step.
 *
 * The single most reassuring thing this product can show is a failure
 * followed by a repair: "it wrote the wrong column name, the database said
 * so, it fixed it, here is the answer" turns a black box into a colleague.
 * So a failed step is not hidden — it is shown, with the repaired attempt
 * indented beneath it.
 *
 * One renderer, used live on the Ask screen and read-only on the history
 * screen. Two would drift.
 */

export interface TraceRow {
  key: string
  icon: ReactNode
  title: string
  detail?: string
  tone: 'neutral' | 'primary' | 'success' | 'warning' | 'destructive'
  /** A repair attempt after a failure, shown indented under it. */
  indented?: boolean
}

/** Live events as rows. Exported for its own tests. */
export function rowsFromEvents(
  events: AgentEvent[],
  dict: ReturnType<typeof useI18n>['dict'],
  fill: ReturnType<typeof useI18n>['t'],
  te: ReturnType<typeof useI18n>['te'],
): TraceRow[] {
  const rows: TraceRow[] = []
  // A tool call that comes after a failure is a repair, and saying so is the
  // whole point of showing the trace.
  let justFailed = false

  events.forEach((event, index) => {
    const key = `${event.type}-${index}`
    switch (event.type) {
      case 'retrieved':
        rows.push({
          key,
          icon: <Search aria-hidden />,
          title: dict.trace.retrieved,
          detail: fill((d) => d.trace.retrievedDetail, {
            count: event.tables.length,
            how:
              dict.retrievalHow[event.how as keyof typeof dict.retrievalHow] ?? event.how,
          }),
          tone: 'neutral',
        })
        break
      case 'routed':
        rows.push({
          key,
          icon: <Route aria-hidden />,
          title: dict.trace.routed,
          detail: fill((d) => d.trace.routedDetail, {
            model: event.model,
            reason:
              dict.routingReason[event.reason as keyof typeof dict.routingReason] ??
              event.reason,
          }),
          tone: 'neutral',
        })
        break
      case 'tool_started':
        rows.push({
          key,
          icon: <Wrench aria-hidden />,
          title: fill((d) => d.trace.toolStarted, { tool: event.tool }),
          tone: 'primary',
          ...(justFailed ? { indented: true } : {}),
        })
        break
      case 'tool_finished':
        rows.push({
          key,
          icon: <Database aria-hidden />,
          title: fill((d) => d.trace.toolFinished, {
            tool: event.tool,
            ms: event.duration_ms,
          }),
          detail: event.summary,
          tone: 'success',
          ...(justFailed ? { indented: true } : {}),
        })
        justFailed = false
        break
      case 'tool_failed':
        rows.push({
          key,
          icon: <AlertCircle aria-hidden />,
          title: fill((d) => d.trace.toolFailed, { tool: event.tool }),
          // The real reason, translated. Not the raw code: a person reading
          // their own trace should not have to look anything up.
          detail: te({ code: event.code, ...(event.params ? { params: event.params } : {}) }),
          tone: 'destructive',
        })
        justFailed = true
        break
      case 'approval_required':
        rows.push({
          key,
          icon: <Hourglass aria-hidden />,
          title: dict.trace.approvalRequired,
          detail: event.summary,
          tone: 'warning',
        })
        break
      case 'finished':
        rows.push({
          key,
          icon: <CheckCircle2 aria-hidden />,
          title: dict.trace.finished,
          detail: fill((d) => d.trace.steps, { count: event.steps }),
          tone: event.status === 'succeeded' ? 'success' : 'warning',
        })
        break
      default:
        // `delta`, `thinking` and `started` belong in the answer, not here.
        break
    }
  })
  return rows
}

/** Persisted steps as rows, for the history screen. */
export function rowsFromSteps(
  steps: StepRecord[],
  dict: ReturnType<typeof useI18n>['dict'],
  fill: ReturnType<typeof useI18n>['t'],
  te: ReturnType<typeof useI18n>['te'],
): TraceRow[] {
  let justFailed = false
  return steps.map((step) => {
    const key = `step-${step.seq}`
    if (step.error_code) {
      justFailed = true
      return {
        key,
        icon: <AlertCircle aria-hidden />,
        title: fill((d) => d.trace.toolFailed, { tool: step.tool ?? step.kind }),
        // With the parameters, so the history screen shows the same
        // sentence the live trace did rather than its placeholders.
        detail: te({
          code: step.error_code,
          ...(step.error_params ? { params: step.error_params } : {}),
        }),
        tone: 'destructive' as const,
      }
    }
    const indented = justFailed && step.kind === 'tool_call'
    justFailed = false
    const iconFor: Record<string, ReactNode> = {
      retrieval: <Search aria-hidden />,
      routing: <Route aria-hidden />,
      tool_call: <Database aria-hidden />,
      model_call: <MessageSquare aria-hidden />,
      answer: <CheckCircle2 aria-hidden />,
      approval_wait: <Hourglass aria-hidden />,
    }
    return {
      key,
      icon: iconFor[step.kind] ?? <Wrench aria-hidden />,
      title: step.tool
        ? fill((d) => d.trace.toolFinished, { tool: step.tool, ms: step.duration_ms })
        : (dict.trace[step.kind as keyof typeof dict.trace] ?? step.kind),
      tone: 'neutral' as const,
      ...(indented ? { indented: true } : {}),
    }
  })
}

export function Trace({
  rows,
  footer,
}: {
  rows: TraceRow[]
  footer?: ReactNode
}) {
  const { dict } = useI18n()
  return (
    <div className="flex h-full flex-col">
      <div className="border-b border-border px-4 py-3">
        <h2 className="text-[12px] font-medium uppercase tracking-wide text-muted-foreground">
          {dict.ask.trace}
        </h2>
      </div>
      {/* Not a live region: announcing every step would read the whole trace
          aloud on each one. The answer itself is the live region. */}
      <ol className="thin-scroll flex-1 overflow-y-auto px-2 py-2">
        {rows.map((row) => (
          <li
            key={row.key}
            className={`flex items-start gap-2 rounded px-2 py-1.5 ${
              row.indented ? 'ml-4 border-l border-border pl-3' : ''
            }`}
          >
            <span
              className={`mt-0.5 shrink-0 [&_svg]:size-3.5 ${
                row.tone === 'destructive'
                  ? 'text-destructive'
                  : row.tone === 'success'
                    ? 'text-success'
                    : row.tone === 'warning'
                      ? 'text-warning'
                      : row.tone === 'primary'
                        ? 'text-primary'
                        : 'text-muted-foreground'
              }`}
            >
              {row.icon}
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-[13px] text-foreground">{row.title}</span>
              {row.detail ? (
                <span className="block break-words text-[12px] text-muted-foreground">
                  {row.detail}
                </span>
              ) : null}
            </span>
          </li>
        ))}
      </ol>
      {footer ? <div className="border-t border-border px-4 py-3">{footer}</div> : null}
    </div>
  )
}

/** Tokens, cost and elapsed, for the foot of the trace. */
export function TraceFooter({
  tokensIn,
  tokensOut,
  costUsd,
  latencyMs,
  cached,
  children,
}: {
  tokensIn: number
  tokensOut: number
  costUsd: number
  latencyMs: number
  cached?: boolean
  children?: ReactNode
}) {
  const { dict, locale, t } = useI18n()
  return (
    <div className="space-y-2">
      <dl className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-muted-foreground">
        <dd className="nums">
          {t((d) => d.trace.tokens, {
            in: formatTokens(tokensIn, locale),
            out: formatTokens(tokensOut, locale),
          })}
        </dd>
        <dd className="nums">{formatCost(costUsd, locale)}</dd>
        <dd className="nums">{formatDuration(latencyMs, locale)}</dd>
        {cached ? <Badge tone="accent">{dict.trace.cached}</Badge> : null}
      </dl>
      {children}
    </div>
  )
}
