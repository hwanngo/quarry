import { useQuery } from '@tanstack/react-query'
import { Download, History } from 'lucide-react'
import { useState } from 'react'
import { RunStatusPill } from '@/components/StatusPill'
import { SqlBlock } from '@/components/SqlBlock'
import { Trace, TraceFooter, rowsFromSteps } from '@/components/Trace'
import { Button } from '@/components/ui/button'
import { Card, CardBody, CardHeader, Empty, Skeleton } from '@/components/ui/primitives'
import { Table, TableWrap, Td, Th, Tr } from '@/components/ui/table'
import { useI18n } from '@/i18n'
import { api, exportUrl } from '@/lib/api'
import { formatCost, formatDateTime, formatDuration } from '@/lib/format'
import type { RunStatus } from '@/lib/types'

const FILTERS: (RunStatus | 'all')[] = ['all', 'succeeded', 'failed', 'awaiting_approval']

/**
 * History, with what each question cost.
 *
 * Every number in monospace with tabular figures, so a column of costs can
 * be compared by eye. A row opens the same trace component the Ask screen
 * uses live — one renderer, so the two cannot drift.
 */
export function Runs() {
  const { dict, locale } = useI18n()
  const [filter, setFilter] = useState<RunStatus | 'all'>('all')
  const [openRun, setOpenRun] = useState<string | null>(null)

  const { data: runs, isLoading } = useQuery({
    queryKey: ['runs', filter],
    queryFn: () => api.runs(filter === 'all' ? { limit: 100 } : { status: filter, limit: 100 }),
  })

  if (isLoading) {
    return (
      <div className="space-y-2 p-4">
        <Skeleton className="h-9 w-full" />
        <Skeleton className="h-9 w-full" />
        <Skeleton className="h-9 w-full" />
      </div>
    )
  }

  return (
    <div className="mx-auto max-w-[1200px] space-y-3 p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h1 className="mr-auto text-[20px] font-semibold">{dict.runs.title}</h1>
        {FILTERS.map((option) => (
          <Button
            key={option}
            variant={filter === option ? 'primary' : 'ghost'}
            size="sm"
            onClick={() => setFilter(option)}
            aria-pressed={filter === option}
          >
            {option === 'all' ? dict.runs.filterAll : dict.runStatus[option]}
          </Button>
        ))}
      </div>

      {!runs || runs.length === 0 ? (
        <Empty
          icon={<History className="size-6" aria-hidden />}
          title={dict.runs.emptyTitle}
          body={dict.runs.emptyBody}
        />
      ) : (
        <TableWrap label={dict.runs.title}>
          <Table>
            <thead>
              <Tr>
                <Th>{dict.runs.when}</Th>
                <Th>{dict.runs.question}</Th>
                <Th>{dict.runs.model}</Th>
                <Th numeric>{dict.runs.steps}</Th>
                <Th numeric>{dict.runs.cost}</Th>
                <Th numeric>{dict.runs.latency}</Th>
                <Th>{dict.runs.status}</Th>
              </Tr>
            </thead>
            <tbody>
              {runs.map((run) => (
                <Tr
                  key={run.id}
                  className="cursor-pointer"
                  onClick={() => setOpenRun(openRun === run.id ? null : run.id)}
                >
                  <Td className="whitespace-nowrap text-muted-foreground">
                    {formatDateTime(run.created_at, locale)}
                  </Td>
                  <Td className="max-w-[360px] truncate">{run.question}</Td>
                  <Td className="font-mono text-[12px] text-muted-foreground">
                    {run.model ?? dict.common.none}
                  </Td>
                  <Td numeric>{run.steps}</Td>
                  <Td numeric>{formatCost(run.cost_usd, locale)}</Td>
                  <Td numeric>{formatDuration(run.latency_ms, locale)}</Td>
                  <Td>
                    <RunStatusPill status={run.status} />
                  </Td>
                </Tr>
              ))}
            </tbody>
          </Table>
        </TableWrap>
      )}

      {openRun ? <RunDetail runId={openRun} onClose={() => setOpenRun(null)} /> : null}
    </div>
  )
}

function RunDetail({ runId, onClose }: { runId: string; onClose: () => void }) {
  const { dict, te, t } = useI18n()
  const { data: run, isLoading } = useQuery({
    queryKey: ['run', runId],
    queryFn: () => api.run(runId),
  })

  if (isLoading || !run) return <Skeleton className="h-48 w-full" />

  return (
    <Card>
      <CardHeader>
        <h2 className="min-w-0 flex-1 truncate text-[14px] font-medium">{run.question}</h2>
        <div className="flex shrink-0 items-center gap-2">
          <Button variant="outline" size="sm" asChild>
            {/* An anchor, not a fetch: the browser's own download beats
                anything we would build for it. */}
            <a href={exportUrl(run.id)} download>
              <Download aria-hidden />
              {dict.runs.export}
            </a>
          </Button>
          <Button variant="ghost" size="sm" onClick={onClose}>
            {dict.common.close}
          </Button>
        </div>
      </CardHeader>
      <CardBody className="grid gap-4 lg:grid-cols-[1fr_320px]">
        <div className="min-w-0 space-y-3">
          {run.answer ? (
            <p className="whitespace-pre-wrap text-[14px] leading-relaxed">{run.answer}</p>
          ) : null}
          {run.error_code ? (
            <p role="alert" className="text-[13px] text-destructive">
              {te({ code: run.error_code })}
            </p>
          ) : null}
          {run.sql_executed.map((sql, index) => (
            <SqlBlock key={index} sql={sql} />
          ))}
        </div>
        <div className="rounded-md border border-border">
          <Trace
            rows={rowsFromSteps(run.steps, dict, t, te)}
            footer={
              <TraceFooter
                tokensIn={run.usage.tokens_in}
                tokensOut={run.usage.tokens_out}
                costUsd={run.cost_usd}
                latencyMs={run.latency_ms}
                cached={run.usage.cached_in > 0}
              />
            }
          />
        </div>
      </CardBody>
    </Card>
  )
}
