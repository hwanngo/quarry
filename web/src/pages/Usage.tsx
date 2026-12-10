import { useQuery } from '@tanstack/react-query'
import { LazyChart } from '@/components/LazyChart'
import { Card, CardBody, Empty, Skeleton } from '@/components/ui/primitives'
import { useI18n } from '@/i18n'
import { api } from '@/lib/api'
import { formatCost, formatCount, formatDuration } from '@/lib/format'
import type { QueryResult } from '@/lib/types'

const DAYS = 30

/**
 * Cost and latency.
 *
 * Percentiles, not averages. An average latency hides the slow tail, and the
 * slow tail is the entire complaint: nobody files a ticket about the median.
 * Each tile states its window, because a number without a period is not a
 * number.
 */
export function Usage() {
  const { dict, locale, t } = useI18n()
  const { data, isLoading } = useQuery({
    queryKey: ['usage', DAYS],
    queryFn: () => api.usage(DAYS),
  })

  if (isLoading) {
    return (
      <div className="grid gap-3 p-4 sm:grid-cols-2 xl:grid-cols-4">
        {[0, 1, 2, 3].map((i) => (
          <Skeleton key={i} className="h-20" />
        ))}
      </div>
    )
  }

  if (!data || data.totals.runs === 0) {
    return <Empty title={dict.usage.title} body={dict.usage.noData} />
  }

  // The server's own window, not the constant asked for, so the tiles cannot
  // claim a period the figures do not cover.
  const window = t((d) => d.usage.window, { days: data.days })

  // `by_day` and `by_model` arrive aggregated; there is nothing to sum.
  const costSeries: QueryResult = {
    columns: [
      { name: dict.runs.when, kind: 'date' },
      { name: dict.usage.cost, kind: 'float' },
    ],
    rows: [...data.by_day]
      .sort((a, b) => a.day.localeCompare(b.day))
      .map((row) => [row.day, row.cost_usd]),
    truncated: false,
    elapsed_ms: 0,
  }

  const modelSeries: QueryResult = {
    columns: [
      { name: dict.runs.model, kind: 'text' },
      { name: dict.usage.questions, kind: 'int' },
    ],
    rows: [...data.by_model]
      .sort((a, b) => b.runs - a.runs)
      .map((row) => [row.model, row.runs]),
    truncated: false,
    elapsed_ms: 0,
  }

  return (
    <div className="mx-auto max-w-[1200px] space-y-4 p-4">
      <h1 className="text-[20px] font-semibold">{dict.usage.title}</h1>

      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
        <Tile label={dict.usage.questions} value={formatCount(data.totals.runs, locale)} window={window} />
        <Tile label={dict.usage.cost} value={formatCost(data.totals.cost_usd, locale)} window={window} />
        <Tile
          label={dict.usage.p50}
          value={formatDuration(data.latency.p50_ms, locale)}
          window={window}
        />
        <Tile
          label={dict.usage.p95}
          value={formatDuration(data.latency.p95_ms, locale)}
          window={window}
          hint={dict.usage.p95Help}
        />
      </div>

      <div className="grid gap-3 xl:grid-cols-2">
        <Card>
          <CardBody>
            <LazyChart
              spec={{
                kind: 'line',
                x: costSeries.columns[0]!.name,
                y: [costSeries.columns[1]!.name],
                title: dict.usage.costOverTime,
              }}
              result={costSeries}
            />
          </CardBody>
        </Card>
        <Card>
          <CardBody>
            <LazyChart
              spec={{
                kind: 'bar',
                x: modelSeries.columns[0]!.name,
                y: [modelSeries.columns[1]!.name],
                title: dict.usage.byModel,
              }}
              result={modelSeries}
            />
          </CardBody>
        </Card>
      </div>
    </div>
  )
}

function Tile({
  label,
  value,
  window,
  hint,
}: {
  label: string
  value: string
  window: string
  hint?: string
}) {
  return (
    <Card>
      <CardBody className="space-y-0.5">
        <p className="text-[12px] font-medium uppercase tracking-wide text-muted-foreground">
          {label}
        </p>
        <p className="nums text-[22px] font-semibold text-foreground">{value}</p>
        {/* In the tile, not in a page heading: a tile screenshotted on its
            own must still say what period it covers. */}
        <p className="text-[12px] text-muted-foreground">{window}</p>
        {hint ? <p className="pt-1 text-[11px] text-muted-foreground">{hint}</p> : null}
      </CardBody>
    </Card>
  )
}
