import { Suspense, lazy } from 'react'
import { Skeleton } from './ui/primitives'
import type { ChartSpec, QueryResult } from '@/lib/types'

/**
 * The chart, fetched when one is actually shown.
 *
 * ECharts is the largest dependency in the app and most questions get a
 * number, not a chart. Loading it eagerly would make every page — the login
 * screen included — pay for a library it may never use.
 */
const Chart = lazy(() => import('./Chart').then((m) => ({ default: m.Chart })))

export function LazyChart(props: { spec: ChartSpec; result: QueryResult }) {
  return (
    <Suspense fallback={<Skeleton className="h-[280px] w-full" />}>
      <Chart {...props} />
    </Suspense>
  )
}
