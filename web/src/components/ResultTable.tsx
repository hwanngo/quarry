import { AlertTriangle } from 'lucide-react'
import { plural, useI18n } from '@/i18n'
import { formatCell, formatCount, isNumeric } from '@/lib/format'
import type { QueryResult } from '@/lib/types'
import { Table, TableWrap, Td, Th, Tr } from './ui/table'

/** How many rows are rendered before the browser starts to feel it. The
 *  server caps what it sends; this caps what we paint. */
const MAX_RENDERED = 200

export function ResultTable({ result }: { result: QueryResult }) {
  const { dict, locale, t } = useI18n()

  if (result.rows.length === 0) {
    return <p className="px-1 py-2 text-[13px] text-muted-foreground">{dict.ask.noRows}</p>
  }

  const rows = result.rows.slice(0, MAX_RENDERED)
  const total = result.total_rows ?? result.rows.length

  return (
    <div className="space-y-2">
      {/* Said before the table, not after: a reader who scrolls a truncated
          table and adds up the column must know it is incomplete before they
          start, not after. */}
      {result.truncated ? (
        <p className="flex items-start gap-2 rounded-md bg-warning/10 px-3 py-2 text-[12px] text-warning">
          <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden />
          {t((d) => d.ask.truncatedWarning, { shown: formatCount(result.rows.length, locale) })}
        </p>
      ) : null}

      <TableWrap label={dict.ask.rows} className="max-h-[420px] overflow-y-auto">
        <Table>
          <thead>
            <Tr>
              {result.columns.map((column) => (
                <Th key={column.name} numeric={isNumeric(column)}>
                  {column.name}
                </Th>
              ))}
            </Tr>
          </thead>
          <tbody>
            {rows.map((row, rowIndex) => (
              // The index is the key: a result has no id, and two identical
              // rows are legitimate.
              <Tr key={rowIndex}>
                {row.map((cell, cellIndex) => {
                  const column = result.columns[cellIndex]
                  return (
                    <Td key={cellIndex} numeric={isNumeric(column)}>
                      {formatCell(cell, column, locale)}
                    </Td>
                  )
                })}
              </Tr>
            ))}
          </tbody>
        </Table>
      </TableWrap>

      <p className="text-[12px] text-muted-foreground">
        {rows.length < total
          ? t(
              (d) =>
                plural(locale, { one: d.ask.rowCountOne, other: d.ask.rowCount }, total),
              {
                shown: formatCount(rows.length, locale),
                total: formatCount(total, locale),
              },
            )
          : t(
              (d) =>
                plural(
                  locale,
                  { one: d.ask.rowCountAllOne, other: d.ask.rowCountAll },
                  total,
                ),
              { total: formatCount(total, locale) },
            )}
        {' · '}
        {formatCount(result.elapsed_ms, locale)}ms
      </p>
    </div>
  )
}
