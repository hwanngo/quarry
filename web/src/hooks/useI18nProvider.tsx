import { useCallback, useMemo, useState, type ReactNode } from 'react'
import {
  I18nContext,
  dictionaries,
  initialLocale,
  interpolate,
  messageForError,
  persistLocale,
  type ApiErrorBody,
  type Dictionary,
  type I18n,
  type Locale,
} from '@/i18n'

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => initialLocale())

  const setLocale = useCallback((next: Locale) => {
    setLocaleState(next)
    persistLocale(next)
  }, [])

  const value = useMemo<I18n>(() => {
    const dict = dictionaries[locale]
    return {
      locale,
      dict,
      setLocale,
      t: (pick: (d: Dictionary) => string, params) => interpolate(pick(dict), params),
      te: (error: ApiErrorBody) => messageForError(dict, error),
    }
  }, [locale, setLocale])

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>
}
