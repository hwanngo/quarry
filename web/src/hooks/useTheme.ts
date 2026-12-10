import { useCallback, useState } from 'react'

const KEY = 'quarry.theme'
export type Theme = 'dark' | 'light'

/**
 * Dark by default, and applied to `<html>` before first paint by a script in
 * index.html — a white flash in a tool people use in a dim room is its own
 * small insult.
 */
export function useTheme(): [Theme, () => void] {
  const [theme, setTheme] = useState<Theme>(() => {
    if (typeof document === 'undefined') return 'dark'
    return document.documentElement.classList.contains('dark') ? 'dark' : 'light'
  })

  const toggle = useCallback(() => {
    setTheme((current) => {
      const next: Theme = current === 'dark' ? 'light' : 'dark'
      document.documentElement.classList.toggle('dark', next === 'dark')
      try {
        localStorage.setItem(KEY, next)
      } catch {
        // Preference lost, app fine.
      }
      return next
    })
  }, [])

  return [theme, toggle]
}
