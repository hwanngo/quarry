import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'
import type { ReactElement } from 'react'
import { I18nProvider } from '@/hooks/useI18nProvider'
import { ResultTable } from './ResultTable'
import { SqlBlock } from './SqlBlock'
import { Trace, rowsFromEvents, rowsFromSteps } from './Trace'
import { RunStatusPill } from './StatusPill'
import { dictionaries, interpolate, messageForError } from '@/i18n'
import type { AgentEvent, QueryResult, StepRecord } from '@/lib/types'

function wrap(ui: ReactElement) {
  return render(<I18nProvider>{ui}</I18nProvider>)
}

const dict = dictionaries['en-US']
const t: Parameters<typeof rowsFromEvents>[2] = (pick, params) =>
  interpolate(pick(dict), params)
const te: Parameters<typeof rowsFromEvents>[3] = (error) => messageForError(dict, error)

describe('the result table', () => {
  const result: QueryResult = {
    columns: [
      { name: 'category', kind: 'text' },
      { name: 'revenue', kind: 'decimal' },
    ],
    rows: [
      ['Beverage', '1234567.89'],
      ['Snack', null],
    ],
    truncated: false,
    elapsed_ms: 12,
  }

  it('is a real table, so a screen reader can announce it', () => {
    // Nothing reproduces row-and-column semantics from CSS.
    wrap(<ResultTable result={result} />)
    const table = screen.getByRole('table')
    expect(within(table).getAllByRole('columnheader')).toHaveLength(2)
    expect(within(table).getAllByRole('row')).toHaveLength(3)
  })

  it('shows a null as a dash and not as an empty cell', () => {
    wrap(<ResultTable result={result} />)
    expect(screen.getByText('—')).toBeInTheDocument()
  })

  it('formats a decimal exactly, without rounding it as a float', () => {
    wrap(<ResultTable result={result} />)
    expect(screen.getByText('1,234,567.89')).toBeInTheDocument()
  })

  it('warns about truncation before the table, not after it', () => {
    // A reader who scrolls a truncated table and sums a column has to know it
    // is incomplete before they start.
    const { container } = wrap(<ResultTable result={{ ...result, truncated: true }} />)
    const warning = screen.getByText(/first 2 rows of a larger result/i)
    const table = screen.getByRole('table')
    // compareDocumentPosition: 4 means the table follows the warning.
    expect(warning.compareDocumentPosition(table) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(container).toBeTruthy()
  })

  it('says so plainly when there are no rows at all', () => {
    wrap(<ResultTable result={{ ...result, rows: [] }} />)
    expect(screen.getByText(dict.ask.noRows)).toBeInTheDocument()
  })
})

describe('the SQL block', () => {
  it('shows the query as content rather than hiding it', () => {
    // The provenance of the number above it. An analyst who cannot see the
    // query has to take the answer on faith.
    wrap(<SqlBlock sql="SELECT count(*) FROM orders" />)
    expect(screen.getByText('SELECT count(*) FROM orders')).toBeInTheDocument()
  })

  it('offers the correction button only when a handler is given', () => {
    const { rerender } = wrap(<SqlBlock sql="SELECT 1" />)
    expect(screen.queryByText(dict.ask.correctSql)).not.toBeInTheDocument()
    rerender(
      <I18nProvider>
        <SqlBlock sql="SELECT 1" onCorrect={() => undefined} />
      </I18nProvider>,
    )
    expect(screen.getByText(dict.ask.correctSql)).toBeInTheDocument()
  })

  it('has an accessible name on the copy button', () => {
    wrap(<SqlBlock sql="SELECT 1" />)
    expect(screen.getByRole('button', { name: dict.ask.copySql })).toBeInTheDocument()
  })
})

describe('the trace', () => {
  const events: AgentEvent[] = [
    { type: 'started', run_id: 'r1', question: 'q' },
    { type: 'retrieved', tables: ['orders', 'products'], how: 'whole_schema', examples: 0 },
    { type: 'routed', model: 'fast', reason: 'default' },
    { type: 'tool_started', tool: 'run_sql', input: {} },
    { type: 'tool_failed', tool: 'run_sql', code: 'QUERY_FAILED' },
    { type: 'tool_started', tool: 'run_sql', input: {} },
    { type: 'tool_finished', tool: 'run_sql', duration_ms: 431, summary: '5 rows' },
    { type: 'finished', status: 'succeeded', answer: 'a', cost_usd: 0, latency_ms: 1, usage: { tokens_in: 1, tokens_out: 1, cached_in: 0 }, steps: 3 },
  ]

  it('leaves the streamed answer out of the step list', () => {
    // `delta` text belongs in the answer; repeating it as a step would show
    // the answer twice.
    const rows = rowsFromEvents([...events, { type: 'delta', text: 'hello' }], dict, t, te)
    expect(rows.some((r) => r.title.includes('hello'))).toBe(false)
  })

  it('shows a failure and marks the attempt that follows it as a repair', () => {
    // "It got it wrong, then fixed it" is the most reassuring thing this
    // product can show, so the relationship is visible rather than implied.
    const rows = rowsFromEvents(events, dict, t, te)
    const failedIndex = rows.findIndex((r) => r.tone === 'destructive')
    expect(failedIndex).toBeGreaterThan(-1)
    expect(rows[failedIndex + 1]?.indented).toBe(true)
  })

  it('translates a failure code instead of printing the code', () => {
    // A person reading their own trace should not have to look anything up.
    const rows = rowsFromEvents(events, dict, t, te)
    const failed = rows.find((r) => r.tone === 'destructive')
    expect(failed?.detail).toBe(dict.error.QUERY_FAILED)
    expect(failed?.detail).not.toContain('QUERY_FAILED')
  })

  it('translates the routing reason the backend sends as a key', () => {
    const rows = rowsFromEvents(events, dict, t, te)
    const routed = rows.find((r) => r.title === dict.trace.routed)
    expect(routed?.detail).toContain(dict.routingReason.default)
  })

  it('falls back to the raw key for a reason it does not know yet', () => {
    // A backend that grows a new routing reason must not render "undefined".
    const rows = rowsFromEvents(
      [{ type: 'routed', model: 'fast', reason: 'brand_new' }],
      dict,
      t,
      te,
    )
    expect(rows[0]?.detail).toContain('brand_new')
  })

  it('is not a live region, so a screen reader is not read the whole trace per step', () => {
    const { container } = wrap(<Trace rows={rowsFromEvents(events, dict, t, te)} />)
    expect(container.querySelector('[aria-live]')).toBeNull()
    // It is still a list, so its length is announced when focused.
    expect(screen.getByRole('list')).toBeInTheDocument()
  })

  it('renders persisted steps with the same component', () => {
    // One renderer for live and historical traces; two would drift.
    const steps: StepRecord[] = [
      { seq: 1, kind: 'retrieval', duration_ms: 0 },
      { seq: 2, kind: 'tool_call', tool: 'run_sql', duration_ms: 431 },
    ]
    const rows = rowsFromSteps(steps, dict, t, te)
    expect(rows).toHaveLength(2)
    expect(rows[1]?.title).toContain('run_sql')
  })
})

describe('status', () => {
  it('carries an icon and a word, never colour alone', () => {
    // 8% of men cannot separate the red from the green, and a screenshot
    // loses whatever legend explained it.
    wrap(<RunStatusPill status="failed" />)
    const pill = screen.getByText(dict.runStatus.failed)
    expect(pill).toBeInTheDocument()
    expect(pill.parentElement?.querySelector('svg')).toBeTruthy()
  })

  it('says the same thing in Vietnamese', () => {
    document.documentElement.lang = 'vi-VN'
    localStorage.setItem('quarry.locale', 'vi-VN')
    wrap(<RunStatusPill status="succeeded" />)
    expect(screen.getByText(dictionaries['vi-VN'].runStatus.succeeded)).toBeInTheDocument()
    localStorage.removeItem('quarry.locale')
  })
})

describe('keyboard use', () => {
  it('reaches every button in the SQL block by tab', async () => {
    const user = userEvent.setup()
    wrap(<SqlBlock sql="SELECT 1" onCorrect={() => undefined} />)
    await user.tab()
    expect(screen.getByRole('button', { name: dict.ask.correctSql })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('button', { name: dict.ask.copySql })).toHaveFocus()
  })
})
