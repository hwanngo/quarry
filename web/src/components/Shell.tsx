import {
  ClipboardCheck,
  Database,
  Gauge,
  History,
  LogOut,
  MessageSquare,
  Moon,
  Sun,
} from 'lucide-react'
import type { ReactNode } from 'react'
import { NavLink } from 'react-router-dom'
import { LOCALE_NAMES, LOCALES, useI18n } from '@/i18n'
import { cn } from '@/lib/utils'
import { Badge } from './ui/primitives'
import { Button } from './ui/button'

/**
 * The frame: a rail on the left, a header, the page.
 *
 * A rail rather than a top nav. There are six destinations and the vertical
 * axis is the one an analyst tool can spare — the horizontal one is where the
 * tables go.
 */

const links = [
  { to: '/ask', icon: MessageSquare, key: 'ask' as const },
  { to: '/sources', icon: Database, key: 'sources' as const },
  { to: '/runs', icon: History, key: 'runs' as const },
  { to: '/approvals', icon: ClipboardCheck, key: 'approvals' as const },
  { to: '/usage', icon: Gauge, key: 'usage' as const },
]

export function Shell({
  children,
  pendingApprovals,
  theme,
  onToggleTheme,
  onSignOut,
  headerRight,
}: {
  children: ReactNode
  pendingApprovals?: number
  theme: 'dark' | 'light'
  onToggleTheme: () => void
  onSignOut: () => void
  headerRight?: ReactNode
}) {
  const { dict, locale, setLocale } = useI18n()

  return (
    <div className="flex h-screen overflow-hidden bg-background">
      {/* Under 768px this becomes a bottom bar; see the media query below. */}
      <nav
        aria-label={dict.app.name}
        className={cn(
          'z-20 flex shrink-0 flex-col border-border bg-surface',
          'max-md:fixed max-md:inset-x-0 max-md:bottom-0 max-md:h-14 max-md:flex-row max-md:border-t',
          // The home indicator on a notched phone sits in the bottom ~34px.
          // Without this the labels are under the user's own thumb bar.
          'max-md:pb-[env(safe-area-inset-bottom)] max-md:h-[calc(3.5rem+env(safe-area-inset-bottom))]',
          'md:w-16 md:border-r lg:w-48',
        )}
      >
        <div className="hidden h-12 items-center gap-2 px-4 md:flex lg:px-4">
          <span className="font-mono text-[15px] font-semibold text-primary">Q</span>
          <span className="hidden text-[14px] font-semibold lg:inline">{dict.app.name}</span>
        </div>

        <ul className="flex flex-1 md:flex-col max-md:w-full">
          {links.map(({ to, icon: Icon, key }) => (
            <li key={to} className="max-md:flex-1">
              <NavLink
                to={to}
                className={({ isActive }) =>
                  cn(
                    'flex items-center gap-3 text-[13px] transition-colors duration-150',
                    'max-md:h-full max-md:flex-col max-md:justify-center max-md:gap-0.5',
                    // 11px left "Ch\u1edd ph\u00ea duy\u1ec7t" 1px from its neighbour at 375px.
                    'max-md:px-0.5 max-md:text-[10px] max-md:leading-tight max-md:text-center',
                    'md:h-10 md:px-4 lg:px-4',
                    isActive
                      ? 'bg-primary/10 text-primary md:border-l-2 md:border-primary'
                      : 'text-muted-foreground hover:bg-surface-raised hover:text-foreground md:border-l-2 md:border-transparent',
                  )
                }
              >
                <Icon className="size-4 shrink-0" aria-hidden />
                {/* The label is always in the accessible tree; at 64px wide
                    it is visually hidden rather than removed, so a screen
                    reader never meets a nav of unnamed icons. */}
                <span className="max-md:inline md:sr-only lg:not-sr-only">
                  {dict.nav[key]}
                </span>
                {key === 'approvals' && pendingApprovals ? (
                  <Badge tone="warning" className="ml-auto max-md:ml-0">
                    {pendingApprovals}
                  </Badge>
                ) : null}
              </NavLink>
            </li>
          ))}
        </ul>
      </nav>

      <div className="flex min-w-0 min-h-0 flex-1 flex-col max-md:pb-[calc(3.5rem+env(safe-area-inset-bottom))]">
        <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border bg-surface px-4">
          {headerRight}
          <div className="ml-auto flex items-center gap-1">
            <label className="sr-only" htmlFor="locale">
              {dict.nav.language}
            </label>
            <select
              id="locale"
              value={locale}
              onChange={(event) => setLocale(event.target.value as typeof locale)}
              // 36px, matching the icon buttons beside it; at h-8 it was 4px shorter.
              className="h-9 cursor-pointer rounded-md border border-border bg-background px-2 text-[13px] text-foreground"
            >
              {LOCALES.map((l) => (
                <option key={l} value={l}>
                  {LOCALE_NAMES[l]}
                </option>
              ))}
            </select>
            <Button
              variant="ghost"
              size="icon"
              onClick={onToggleTheme}
              aria-label={`${dict.nav.theme}: ${theme === 'dark' ? dict.nav.themeDark : dict.nav.themeLight}`}
            >
              {theme === 'dark' ? <Moon aria-hidden /> : <Sun aria-hidden />}
            </Button>
            <Button variant="ghost" size="icon" onClick={onSignOut} aria-label={dict.nav.signOut}>
              <LogOut aria-hidden />
            </Button>
          </div>
        </header>
        {/* The shell owns the viewport; this is the only thing that scrolls.
            Ask fills it exactly and scrolls its own conversation inside. */}
        <main className="thin-scroll flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto">
          {children}
        </main>
      </div>
    </div>
  )
}
