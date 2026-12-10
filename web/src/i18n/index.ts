import { createContext, useContext } from 'react'
import { enUS } from './en-US'
import { viVN } from './vi-VN'
import type { Dictionary, ErrorCode, Locale } from './types'

export type { Dictionary, ErrorCode, Locale }

export const dictionaries: Record<Locale, Dictionary> = {
  'en-US': enUS,
  'vi-VN': viVN,
}

export const LOCALES: Locale[] = ['en-US', 'vi-VN']

/** What each locale calls itself. Never translated — a Vietnamese speaker
 *  looking for their language looks for "Tiếng Việt", not "Vietnamese". */
export const LOCALE_NAMES: Record<Locale, string> = {
  'en-US': 'English',
  'vi-VN': 'Tiếng Việt',
}

/**
 * Fill `{placeholders}` from a params object.
 *
 * A missing param leaves the placeholder visible rather than printing
 * `undefined`: a visible `{table}` is a bug report, and "Table undefined is
 * not allowed" is a support ticket.
 */
export function interpolate(
  template: string,
  params?: Record<string, string | number | undefined>,
): string {
  if (!params) return template
  return template.replace(/\{(\w+)\}/g, (whole, key: string) => {
    const value = params[key]
    return value === undefined || value === null ? whole : String(value)
  })
}

/**
 * Pick the form of a counted phrase that the locale calls for.
 *
 * English distinguishes one from many; Vietnamese does not — "1 dòng" and
 * "5 dòng" are both right. That is a fact about the languages, so it comes
 * from `Intl.PluralRules` rather than from a rule written here: a dictionary
 * that supplies only `other` is correct for Vietnamese and gets `other` for
 * every count, with no special case naming the locale.
 */
export function plural(
  locale: Locale,
  forms: { one?: string | undefined; other: string },
  count: number,
): string {
  if (new Intl.PluralRules(locale).select(count) === 'one' && forms.one) {
    return forms.one
  }
  return forms.other
}

/** A `{ code, params }` error from the backend. */
export interface ApiErrorBody {
  code: string
  params?: Record<string, string>
  detail?: string
}

/**
 * Turn a backend error into a sentence.
 *
 * An unknown code falls back to the code itself rather than to a generic
 * "an error occurred": the code is at least actionable, and a generic message
 * would hide a backend that has moved on without the frontend.
 */
export function messageForError(dict: Dictionary, error: ApiErrorBody): string {
  const template = dict.error[error.code as ErrorCode]
  if (!template) return error.detail ? `${error.code}: ${error.detail}` : error.code
  return interpolate(template, error.params)
}

export interface I18n {
  locale: Locale
  dict: Dictionary
  setLocale: (locale: Locale) => void
  /** Interpolating lookup: `t(d => d.ask.rowCount, { shown, total })`. */
  t: (
    pick: (d: Dictionary) => string,
    params?: Record<string, string | number | undefined>,
  ) => string
  /** A backend `{ code, params }` as a sentence. */
  te: (error: ApiErrorBody) => string
}

export const I18nContext = createContext<I18n | null>(null)

export function useI18n(): I18n {
  const ctx = useContext(I18nContext)
  // A thrown error rather than a silent English default: a provider missing
  // from the tree is a wiring bug, and a default would hide it until a
  // Vietnamese user saw English.
  if (!ctx) throw new Error('useI18n must be used inside <I18nProvider>')
  return ctx
}

const STORAGE_KEY = 'quarry.locale'

/** The locale to start in: what the user chose, else what the browser asks
 *  for, else en-US. */
export function initialLocale(
  storage: Pick<Storage, 'getItem'> | null = typeof localStorage === 'undefined'
    ? null
    : localStorage,
  languages: readonly string[] = typeof navigator === 'undefined' ? [] : navigator.languages,
): Locale {
  const saved = storage?.getItem(STORAGE_KEY)
  if (saved === 'en-US' || saved === 'vi-VN') return saved
  for (const lang of languages) {
    if (lang.toLowerCase().startsWith('vi')) return 'vi-VN'
    if (lang.toLowerCase().startsWith('en')) return 'en-US'
  }
  return 'en-US'
}

export function persistLocale(locale: Locale): void {
  try {
    localStorage.setItem(STORAGE_KEY, locale)
  } catch {
    // A browser with storage disabled still gets a working app for this
    // session; only the preference is lost.
  }
  if (typeof document !== 'undefined') document.documentElement.lang = locale
}
