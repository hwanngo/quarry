import type { Locale } from '@/i18n'
import type { CellValue, ResultColumn } from './types'

/**
 * Formatting numbers, money, dates and durations.
 *
 * All of it locale-aware through `Intl`, because `1.234.567 ₫` against
 * `₫1,234,567` is not a cosmetic difference to a Vietnamese analyst — the
 * thousands separator and the decimal point swap, and a misread by a factor
 * of a thousand is the kind of mistake that reaches a board paper.
 */

const cache = new Map<string, Intl.NumberFormat>()

function numberFormat(locale: Locale, options: Intl.NumberFormatOptions): Intl.NumberFormat {
  // Intl formatters are expensive to construct and this runs per table cell.
  const key = `${locale}:${JSON.stringify(options)}`
  let formatter = cache.get(key)
  if (!formatter) {
    formatter = new Intl.NumberFormat(locale, options)
    cache.set(key, formatter)
  }
  return formatter
}

export function formatNumber(value: number, locale: Locale, maxFractionDigits = 2): string {
  return numberFormat(locale, { maximumFractionDigits: maxFractionDigits }).format(value)
}

/**
 * A count: no decimals, grouped.
 */
export function formatCount(value: number, locale: Locale): string {
  return numberFormat(locale, { maximumFractionDigits: 0 }).format(value)
}

/**
 * USD cost.
 *
 * Four decimals, not two: a question costs $0.0012, and `$0.00` tells the
 * reader the feature is free when the monthly bill says otherwise. Below a
 * hundredth of a cent it says `<$0.0001` rather than rounding to zero.
 */
export function formatCost(usd: number, locale: Locale): string {
  if (usd === 0) return numberFormat(locale, { style: 'currency', currency: 'USD' }).format(0)
  if (usd < 0.0001) {
    return `<${numberFormat(locale, {
      style: 'currency',
      currency: 'USD',
      minimumFractionDigits: 4,
    }).format(0.0001)}`
  }
  return numberFormat(locale, {
    style: 'currency',
    currency: 'USD',
    minimumFractionDigits: usd < 1 ? 4 : 2,
    maximumFractionDigits: usd < 1 ? 4 : 2,
  }).format(usd)
}

/**
 * A duration, in the largest unit that keeps it readable.
 *
 * A local model answers in 20–40 seconds, so `24,183ms` is the common case
 * and it is unreadable; `24.2s` is the same number a person can compare.
 */
export function formatDuration(ms: number, locale: Locale): string {
  if (ms < 1000) return `${formatCount(Math.round(ms), locale)}ms`
  if (ms < 60_000) return `${formatNumber(ms / 1000, locale, 1)}s`
  const minutes = Math.floor(ms / 60_000)
  const seconds = Math.round((ms % 60_000) / 1000)
  return `${minutes}m ${seconds}s`
}

export function formatTokens(count: number, locale: Locale): string {
  if (count < 10_000) return formatCount(count, locale)
  return `${formatNumber(count / 1000, locale, 1)}k`
}

export function formatDateTime(iso: string, locale: Locale): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return new Intl.DateTimeFormat(locale, {
    dateStyle: 'medium',
    timeStyle: 'short',
  }).format(date)
}

export function formatDate(iso: string, locale: Locale): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return new Intl.DateTimeFormat(locale, { dateStyle: 'medium' }).format(date)
}

/**
 * How long ago, or how long until.
 *
 * Used for "expires in 20 minutes" on the approvals queue, where an absolute
 * timestamp makes the reader do arithmetic under time pressure.
 */
export function formatRelative(iso: string, locale: Locale, now = Date.now()): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  const seconds = Math.round((date.getTime() - now) / 1000)
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' })

  const units: [Intl.RelativeTimeFormatUnit, number][] = [
    ['second', 60],
    ['minute', 60],
    ['hour', 24],
    ['day', 7],
    ['week', 4.345],
    ['month', 12],
  ]
  let value = seconds
  for (const [unit, step] of units) {
    if (Math.abs(value) < step) return rtf.format(Math.round(value), unit)
    value /= step
  }
  return rtf.format(Math.round(value), 'year')
}

/**
 * A result cell, as text.
 *
 * Numeric columns are grouped and right-aligned by the table; everything else
 * is shown as the server sent it. A null is `—`, never the empty string: an
 * empty cell and a null cell mean different things and a reader must be able
 * to tell them apart.
 */
export function formatCell(
  value: CellValue,
  column: ResultColumn | undefined,
  locale: Locale,
): string {
  if (value === null || value === undefined) return '—'
  if (typeof value === 'boolean') return value ? 'true' : 'false'

  const kind = column?.kind
  if (typeof value === 'number') {
    return kind === 'int' ? formatCount(value, locale) : formatNumber(value, locale, 4)
  }
  if (typeof value === 'string' && (kind === 'decimal' || kind === 'int' || kind === 'float')) {
    // Decimals arrive as strings to keep them exact — formatting them as a
    // JS number would silently round money.
    const asNumber = Number(value)
    if (!Number.isNaN(asNumber) && Number.isFinite(asNumber)) {
      const digits = value.includes('.') ? (value.split('.')[1]?.length ?? 0) : 0
      return numberFormat(locale, {
        minimumFractionDigits: Math.min(digits, 4),
        maximumFractionDigits: Math.min(digits, 4),
      }).format(asNumber)
    }
  }
  if (typeof value === 'string') return value
  return JSON.stringify(value)
}

/** Should this column be right-aligned? Numbers compare down a column only
 *  if their digits line up. */
export function isNumeric(column: ResultColumn | undefined): boolean {
  return column?.kind === 'int' || column?.kind === 'float' || column?.kind === 'decimal'
}
