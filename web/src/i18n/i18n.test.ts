// This test reads both dictionaries off disk to compare them, so it needs
// node's types. Loaded for this file alone rather than added to
// tsconfig.app.json's `types`, which would let application code reach for
// `process` and `fs` without the compiler objecting. vitest 3 happened to
// pull these in through `vitest/globals`; vitest 4 does not, which is how the
// dependency came to light.
/// <reference types="node" />
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { dictionaries, initialLocale, interpolate, messageForError, plural } from './index'
import type { Dictionary } from './types'

/** Every leaf path in a dictionary, as dotted keys. */
function paths(value: unknown, prefix = ''): string[] {
  if (typeof value === 'string') return [prefix]
  if (value && typeof value === 'object') {
    return Object.entries(value).flatMap(([k, v]) =>
      paths(v, prefix ? `${prefix}.${k}` : k),
    )
  }
  return []
}

function at(dict: Dictionary, path: string): string {
  return path
    .split('.')
    .reduce<unknown>((acc, k) => (acc as Record<string, unknown>)[k], dict) as string
}

/**
 * Singular forms, which a language only has if its grammar marks one.
 *
 * English distinguishes "1 row" from "2 rows"; Vietnamese writes "dòng" for
 * both. So these keys are present in `en-US` and absent from `vi-VN`, and
 * that asymmetry is the languages' rather than an oversight — `plural()`
 * falls back to the general form when a locale omits one.
 *
 * Exempted by SUFFIX, not by listing each key, because the next counted
 * phrase will have the same shape and the same reason.
 */
const SINGULAR_SUFFIX = 'One'

describe('the two languages stay in step', () => {
  it('has exactly the same keys in en-US and vi-VN', () => {
    const counted = (k: string) => k.endsWith(SINGULAR_SUFFIX)
    const en = paths(dictionaries['en-US']).sort()
    const vi = paths(dictionaries['vi-VN']).sort()
    // Reported as a diff rather than a count, so a failure names the key.
    expect(vi.filter((k) => !en.includes(k))).toEqual([])
    expect(en.filter((k) => !vi.includes(k) && !counted(k))).toEqual([])
  })

  it('gives every singular form a general form to fall back to', () => {
    // The exemption above is only safe while the general key exists: an
    // en-US `fooOne` with no `foo` would print nothing in Vietnamese.
    const en = paths(dictionaries['en-US'])
    const orphans = en
      .filter((k) => k.endsWith(SINGULAR_SUFFIX))
      .filter((k) => !en.includes(k.slice(0, -SINGULAR_SUFFIX.length)))
    expect(orphans).toEqual([])
  })

  it('uses the singular only where the locale asks for one', () => {
    expect(plural('en-US', { one: '1 row', other: '{n} rows' }, 1)).toBe('1 row')
    expect(plural('en-US', { one: '1 row', other: '{n} rows' }, 2)).toBe('{n} rows')
    // Vietnamese has no singular to supply, and must not be handed English's.
    expect(plural('vi-VN', { other: '{n} dòng' }, 1)).toBe('{n} dòng')
    expect(plural('vi-VN', { other: '{n} dòng' }, 5)).toBe('{n} dòng')
    // A locale that marks one, handed a dictionary without a singular, still
    // renders rather than returning undefined.
    expect(plural('en-US', { other: '{n} rows' }, 1)).toBe('{n} rows')
  })

  /**
   * Keys that are legitimately identical in both languages. Named, with the
   * reason, rather than loosening the rule: the next identical pair should
   * have to justify itself here.
   */
  const SAME_IN_BOTH = new Set([
    // Vietnamese uses the English loanword; "thư điện tử" is nobody's label
    // on a login form.
    'auth.email',
    // "ms" is a unit symbol, not a word.
    'trace.toolFinished',
  ])

  it('leaves no Vietnamese string empty or still in English', () => {
    const en = dictionaries['en-US']
    const vi = dictionaries['vi-VN']
    const untranslated: string[] = []
    for (const path of paths(en)) {
      // A singular form Vietnamese does not have; `plural()` falls back.
      if (path.endsWith(SINGULAR_SUFFIX)) continue
      const e = at(en, path)
      const v = at(vi, path)
      expect(v.length, path).toBeGreaterThan(0)
      // Two reasons two languages legitimately agree:
      //   - a proper noun or a product name
      //   - a pure format template: once the placeholders are removed there
      //     is no prose left, so there is nothing to translate
      const prose = e.replace(/\{\w+\}/g, '').replace(/[^\p{L}]/gu, '')
      const sameOnPurpose =
        /^(app\.name|sourceKind\.)/.test(path) ||
        prose.length === 0 ||
        SAME_IN_BOTH.has(path)
      if (e === v && !sameOnPurpose) untranslated.push(path)
    }
    expect(untranslated).toEqual([])
  })

  it('uses the same placeholders in both languages', () => {
    // A Vietnamese string missing {total} renders a sentence with a hole in
    // it, which no type checker would catch.
    const en = dictionaries['en-US']
    const vi = dictionaries['vi-VN']
    const placeholders = (s: string) => (s.match(/\{(\w+)\}/g) ?? []).sort()
    for (const path of paths(en)) {
      if (path.endsWith(SINGULAR_SUFFIX)) {
        // No Vietnamese counterpart to compare against — but the singular
        // must still carry the same placeholders as the general form it
        // replaces, or "1 of 5 row" loses a number.
        const general = path.slice(0, -SINGULAR_SUFFIX.length)
        expect(placeholders(at(en, path)), path).toEqual(placeholders(at(en, general)))
        continue
      }
      expect(placeholders(at(vi, path)), path).toEqual(placeholders(at(en, path)))
    }
  })
})

describe('every error code the backend can send has a sentence', () => {
  // Read from the Rust source, not from a list someone remembered to update.
  // Resolved from the repository root rather than from import.meta.url:
  // jsdom rewrites the test module's URL, so a relative URL does not resolve
  // to a file here.
  const rust = readFileSync(resolve(process.cwd(), '../crates/core/src/error.rs'), 'utf8')

  function rustCodes(): string[] {
    const body = rust.slice(rust.indexOf('pub enum ErrorCode'))
    const enumBody = body.slice(body.indexOf('{') + 1, body.indexOf('\n}'))
    return [...enumBody.matchAll(/^\s{4}([A-Z][A-Za-z]+),\s*$/gm)]
      .map((m) => m[1]!)
      // CamelCase to SCREAMING_SNAKE, the same transformation `as_str` does.
      .map((v) => v.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toUpperCase())
  }

  it('finds the enum, so this test cannot pass by reading nothing', () => {
    expect(rustCodes().length).toBeGreaterThan(30)
    expect(rustCodes()).toContain('SQL_WRITE_BLOCKED')
  })

  it.each(['en-US', 'vi-VN'] as const)('%s covers every code', (locale) => {
    const dict = dictionaries[locale]
    const missing = rustCodes().filter((code) => !(code in dict.error))
    expect(missing).toEqual([])
  })

  it('has no entry for a code the backend cannot send', () => {
    // A stale entry is dead weight and suggests the backend still sends it.
    const codes = rustCodes()
    const extra = Object.keys(dictionaries['en-US'].error).filter((c) => !codes.includes(c))
    expect(extra).toEqual([])
  })
})

describe('interpolation', () => {
  it('fills placeholders from params', () => {
    expect(interpolate('{a} and {b}', { a: '1', b: 2 })).toBe('1 and 2')
  })

  it('leaves a missing param visible rather than printing undefined', () => {
    // A visible {table} is a bug report. "Table undefined is not allowed" is
    // a support ticket.
    expect(interpolate('no {table}', {})).toBe('no {table}')
    expect(interpolate('no {table}', { table: undefined })).toBe('no {table}')
  })

  it('ignores a template with no placeholders', () => {
    expect(interpolate('plain', { a: '1' })).toBe('plain')
  })
})

describe('backend errors become sentences', () => {
  const dict = dictionaries['en-US']

  it('fills the params the backend sent', () => {
    const msg = messageForError(dict, {
      code: 'SQL_TABLE_NOT_ALLOWED',
      params: { table: 'payroll' },
    })
    expect(msg).toBe('There is no table called payroll in this source.')
  })

  it('falls back to the code itself for one it does not know', () => {
    // Not to a generic "an error occurred": that would hide a backend that
    // has moved on without the frontend.
    expect(messageForError(dict, { code: 'BRAND_NEW_CODE' })).toBe('BRAND_NEW_CODE')
    expect(messageForError(dict, { code: 'NEW', detail: 'why' })).toBe('NEW: why')
  })

  it('translates the same code into Vietnamese', () => {
    const msg = messageForError(dictionaries['vi-VN'], {
      code: 'SQL_TABLE_NOT_ALLOWED',
      params: { table: 'payroll' },
    })
    expect(msg).toContain('payroll')
    expect(msg).not.toContain('There is no table')
  })
})

describe('the starting locale', () => {
  const storage = (value: string | null) => ({ getItem: () => value })

  it('prefers what the user chose', () => {
    expect(initialLocale(storage('vi-VN'), ['en-GB'])).toBe('vi-VN')
  })

  it('falls back to what the browser asks for', () => {
    expect(initialLocale(storage(null), ['vi', 'en'])).toBe('vi-VN')
    expect(initialLocale(storage(null), ['vi-VN'])).toBe('vi-VN')
    expect(initialLocale(storage(null), ['en-US'])).toBe('en-US')
  })

  it('ignores a stored value that is not a locale we have', () => {
    expect(initialLocale(storage('klingon'), ['vi'])).toBe('vi-VN')
  })

  it('ends at en-US when nothing says otherwise', () => {
    expect(initialLocale(storage(null), [])).toBe('en-US')
    expect(initialLocale(storage(null), ['fr-FR'])).toBe('en-US')
  })
})
