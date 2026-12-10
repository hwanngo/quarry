import { describe, expect, it } from 'vitest'
import {
  formatCell,
  formatCost,
  formatCount,
  formatDuration,
  formatRelative,
  formatTokens,
  isNumeric,
} from './format'
import type { ResultColumn } from './types'

const col = (kind: ResultColumn['kind']): ResultColumn => ({ name: 'c', kind })

describe('numbers follow the locale', () => {
  it('swaps the separators for Vietnamese', () => {
    // 1.234.567 against 1,234,567. A misread here is a factor of a thousand.
    expect(formatCount(1234567, 'en-US')).toBe('1,234,567')
    expect(formatCount(1234567, 'vi-VN')).toBe('1.234.567')
  })

  it('formats cost to four decimals while it is small', () => {
    // $0.00 would tell the reader the feature is free when the monthly bill
    // says otherwise.
    expect(formatCost(0.0012, 'en-US')).toBe('$0.0012')
    expect(formatCost(12.5, 'en-US')).toBe('$12.50')
  })

  it('says below a hundredth of a cent rather than rounding to zero', () => {
    expect(formatCost(0.00001, 'en-US')).toBe('<$0.0001')
  })

  it('shows a real zero as zero', () => {
    // A free run (cache hit, local model) is genuinely $0.00, and "<$0.0001"
    // would be a lie about it.
    expect(formatCost(0, 'en-US')).toBe('$0.00')
  })
})

describe('durations are readable at the scale a local model actually takes', () => {
  it('uses seconds past a second', () => {
    // 24,183ms is the common case for a local model and nobody can read it.
    expect(formatDuration(24183, 'en-US')).toBe('24.2s')
  })

  it('keeps milliseconds for a fast query', () => {
    expect(formatDuration(431, 'en-US')).toBe('431ms')
  })

  it('uses minutes past a minute', () => {
    expect(formatDuration(125_000, 'en-US')).toBe('2m 5s')
  })
})

describe('tokens', () => {
  it('abbreviates past ten thousand', () => {
    expect(formatTokens(4321, 'en-US')).toBe('4,321')
    expect(formatTokens(48_200, 'en-US')).toBe('48.2k')
  })
})

describe('relative time, for the approvals queue', () => {
  const now = Date.parse('2026-12-10T12:00:00Z')

  it('says how long until something expires', () => {
    expect(formatRelative('2026-12-10T12:20:00Z', 'en-US', now)).toBe('in 20 minutes')
  })

  it('says how long ago something happened', () => {
    expect(formatRelative('2026-12-10T09:00:00Z', 'en-US', now)).toBe('3 hours ago')
  })

  it('works in Vietnamese', () => {
    expect(formatRelative('2026-12-10T12:20:00Z', 'vi-VN', now)).toContain('20 phút')
  })

  it('hands back an unparseable value rather than showing Invalid Date', () => {
    expect(formatRelative('not a date', 'en-US', now)).toBe('not a date')
  })
})

describe('result cells', () => {
  it('shows a null as a dash, not as an empty cell', () => {
    // An empty string and a null mean different things, and a reader must be
    // able to tell which they are looking at.
    expect(formatCell(null, col('text'), 'en-US')).toBe('—')
    expect(formatCell('', col('text'), 'en-US')).toBe('')
  })

  it('keeps a decimal exact rather than rounding it as a float', () => {
    // Decimals arrive as strings precisely so money is not rounded in
    // transit; formatting them through Number would undo that.
    expect(formatCell('1234.56', col('decimal'), 'en-US')).toBe('1,234.56')
    expect(formatCell('1234.56', col('decimal'), 'vi-VN')).toBe('1.234,56')
  })

  it('does not invent decimal places a value did not have', () => {
    expect(formatCell('3687700939', col('decimal'), 'en-US')).toBe('3,687,700,939')
  })

  it('leaves a non-numeric string in a numeric column alone', () => {
    // A masked value in a numeric column must not become NaN.
    expect(formatCell('***', col('decimal'), 'en-US')).toBe('***')
  })

  it('formats integers without decimals', () => {
    expect(formatCell(4267, col('int'), 'en-US')).toBe('4,267')
  })

  it('right-aligns only the numeric kinds', () => {
    expect(isNumeric(col('int'))).toBe(true)
    expect(isNumeric(col('decimal'))).toBe(true)
    expect(isNumeric(col('text'))).toBe(false)
    expect(isNumeric(col('date'))).toBe(false)
    expect(isNumeric(undefined)).toBe(false)
  })

  it('shows a boolean as a word', () => {
    expect(formatCell(true, col('bool'), 'en-US')).toBe('true')
  })
})
