import * as echarts from 'echarts/core'
import { BarChart, LineChart, PieChart, ScatterChart } from 'echarts/charts'
import {
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
} from 'echarts/components'
import { CanvasRenderer } from 'echarts/renderers'
import { useEffect, useRef } from 'react'
import { useI18n } from '@/i18n'
import type { ChartSpec, QueryResult } from '@/lib/types'

// Only what is used, registered once: the full ECharts bundle is ~1MB and
// this needs four chart types.
echarts.use([
  BarChart,
  LineChart,
  PieChart,
  ScatterChart,
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
  CanvasRenderer,
])

/**
 * A series palette derived from the theme, not a rainbow.
 *
 * Ordered so that adjacent series stay distinguishable in greyscale as well
 * as in colour — a chart is screenshotted and printed more often than anyone
 * expects.
 */
const SERIES = [
  'var(--primary)',
  'var(--accent)',
  'var(--success)',
  'var(--destructive)',
  'var(--warning)',
  '#8b7ff5',
  '#4cc9c0',
]

function cssVar(name: string): string {
  if (typeof document === 'undefined') return '#888888'
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || '#888888'
}

function resolve(colour: string): string {
  const match = /^var\((--[\w-]+)\)$/.exec(colour)
  return match ? cssVar(match[1]!) : colour
}

/**
 * The chart the agent proposed, drawn from the result it proposed it for.
 *
 * The spec names columns; the data comes from the same `QueryResult` shown in
 * the table above it. So the chart and the table cannot disagree — they are
 * two views of one array, not two queries.
 */
export function Chart({ spec, result }: { spec: ChartSpec; result: QueryResult }) {
  const container = useRef<HTMLDivElement>(null)
  const { dict, locale } = useI18n()

  useEffect(() => {
    const element = container.current
    if (!element) return

    const chart = echarts.init(element, undefined, { renderer: 'canvas' })
    const names = result.columns.map((c) => c.name)
    const xIndex = names.indexOf(spec.x)
    const yIndices = spec.y.map((y) => names.indexOf(y)).filter((i) => i >= 0)

    // A spec naming a column the result does not have is the agent's mistake,
    // not the user's: draw nothing rather than an empty axis.
    if (xIndex < 0 || yIndices.length === 0) {
      chart.dispose()
      return
    }

    const categories = result.rows.map((row) => String(row[xIndex] ?? ''))
    const foreground = cssVar('--muted-foreground')
    const border = cssVar('--border')
    const palette = SERIES.map(resolve)

    const axisCommon = {
      axisLine: { lineStyle: { color: border } },
      axisLabel: { color: foreground, fontSize: 11, fontFamily: 'Fira Sans' },
      splitLine: { lineStyle: { color: border, opacity: 0.4 } },
    }

    if (spec.kind === 'pie') {
      const valueIndex = yIndices[0]!
      chart.setOption({
        color: palette,
        tooltip: { trigger: 'item' },
        legend: { textStyle: { color: foreground, fontSize: 11 }, bottom: 0 },
        series: [
          {
            type: 'pie',
            radius: ['45%', '70%'],
            data: result.rows.map((row, i) => ({
              name: categories[i],
              value: Number(row[valueIndex] ?? 0),
            })),
            label: { color: foreground, fontSize: 11 },
          },
        ],
      })
    } else {
      chart.setOption({
        color: palette,
        // Always on: a chart without a tooltip makes the reader estimate
        // values off an axis, which is exactly the guessing this tool exists
        // to remove.
        tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
        legend:
          yIndices.length > 1
            ? { textStyle: { color: foreground, fontSize: 11 }, top: 0 }
            : undefined,
        grid: { left: 56, right: 16, top: yIndices.length > 1 ? 32 : 12, bottom: 32 },
        xAxis: {
          type: 'category',
          data: categories,
          // Named, always. An unlabelled axis is not a chart.
          name: spec.x,
          nameLocation: 'middle',
          nameGap: 26,
          nameTextStyle: { color: foreground, fontSize: 11 },
          ...axisCommon,
        },
        yAxis: { type: 'value', ...axisCommon },
        series: yIndices.map((index) => ({
          name: names[index],
          type: spec.kind === 'area' ? 'line' : spec.kind,
          ...(spec.kind === 'area' ? { areaStyle: { opacity: 0.18 } } : {}),
          ...(spec.stacked ? { stack: 'total' } : {}),
          smooth: false,
          symbolSize: 5,
          data: result.rows.map((row) => Number(row[index] ?? 0)),
        })),
      })
    }

    const observer = new ResizeObserver(() => chart.resize())
    observer.observe(element)
    return () => {
      observer.disconnect()
      chart.dispose()
    }
    // Redrawn when the locale changes too: the tooltip's number formatting
    // follows it.
  }, [spec, result, locale])

  const names = result.columns.map((c) => c.name)
  if (!names.includes(spec.x) || !spec.y.some((y) => names.includes(y))) {
    return <p className="py-4 text-[13px] text-muted-foreground">{dict.chart.noChart}</p>
  }

  return (
    <figure className="space-y-1">
      {spec.title ? (
        <figcaption className="text-[13px] font-medium text-foreground">{spec.title}</figcaption>
      ) : null}
      <div ref={container} className="h-[280px] w-full" role="img" aria-label={spec.title ?? ''} />
    </figure>
  )
}
