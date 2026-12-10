import { useQuery } from '@tanstack/react-query'
import { Navigate, Route, Routes } from 'react-router-dom'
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
      <Routes>
        <Route path="/" element={<Navigate to="/ask" replace />} />
        <Route path="/ask" element={<Ask />} />
        <Route path="/sources" element={<Sources />} />
        <Route path="/runs" element={<Runs />} />
        <Route path="/approvals" element={<Approvals />} />
        <Route path="/usage" element={<Usage />} />
        {/* Any other path goes to Ask rather than to a 404: a deep link that
            no longer exists should land somewhere useful. */}
        <Route path="*" element={<Navigate to="/ask" replace />} />
      </Routes>
    </Shell>
  )
}
