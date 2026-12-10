import { useQuery } from '@tanstack/react-query'
import { Navigate, Route, Routes, useLocation } from 'react-router-dom'
import { ErrorBoundary } from '@/components/ErrorBoundary'
import { Shell } from '@/components/Shell'
import { Skeleton } from '@/components/ui/primitives'
import { useAuth } from '@/hooks/useAuth'
import { useTheme } from '@/hooks/useTheme'
import { api } from '@/lib/api'
import { Approvals } from '@/pages/Approvals'
import { Ask } from '@/pages/Ask'
import { Login } from '@/pages/Login'
import { Runs } from '@/pages/Runs'
import { Sources } from '@/pages/Sources'
import { Usage } from '@/pages/Usage'

export function App() {
  const { me, loading } = useAuth()
  const location = useLocation()
  const [theme, toggleTheme] = useTheme()
  const { signOut } = useAuth()

  // The approvals badge: a pending write that nobody notices defeats the
  // point of asking.
  const { data: actions } = useQuery({
    queryKey: ['actions'],
    queryFn: api.actions,
    enabled: me !== null,
    refetchInterval: 30_000,
  })

  if (loading) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-background">
        <Skeleton className="h-24 w-64" />
      </div>
    )
  }

  if (!me) return <Login />

  const pending = actions?.filter((a) => a.status === 'pending').length ?? 0

  return (
    <Shell
      theme={theme}
      onToggleTheme={toggleTheme}
      onSignOut={signOut}
      pendingApprovals={pending}
    >
      {/* Inside the shell, so a screen that throws costs the screen and not
          the navigation. Keyed on the path: walking away from a broken
          screen is the first thing anyone tries, and it has to work. */}
      <ErrorBoundary resetKey={location.pathname} keepsNavigation>
        <Routes>
          <Route path="/" element={<Navigate to="/ask" replace />} />
          <Route path="/ask" element={<Ask />} />
          <Route path="/sources" element={<Sources />} />
          <Route path="/runs" element={<Runs />} />
          <Route path="/approvals" element={<Approvals />} />
          <Route path="/usage" element={<Usage />} />
          {/* Any other path goes to Ask rather than to a 404: a deep link
              that no longer exists should land somewhere useful. */}
          <Route path="*" element={<Navigate to="/ask" replace />} />
        </Routes>
      </ErrorBoundary>
    </Shell>
  )
}
