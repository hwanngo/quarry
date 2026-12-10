import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createContext, useCallback, useContext, useMemo, type ReactNode } from 'react'
import { ApiError, api, storeToken, storedToken } from '@/lib/api'
import type { Me } from '@/lib/types'

interface Auth {
  me: Me | null
  loading: boolean
  signIn: (email: string, password: string) => Promise<void>
  register: (body: Parameters<typeof api.register>[0]) => Promise<void>
  signOut: () => void
}

const AuthContext = createContext<Auth | null>(null)

export function AuthProvider({ children }: { children: ReactNode }) {
  const queryClient = useQueryClient()

  const { data, isLoading } = useQuery({
    queryKey: ['me'],
    queryFn: api.me,
    // No token means no request: asking and getting a 401 would put a red
    // line in the console on every visit to the login page.
    enabled: storedToken() !== null,
    retry: (count, error) => !(error instanceof ApiError && error.isAuthFailure) && count < 2,
    staleTime: 60_000,
  })

  const signIn = useCallback(
    async (email: string, password: string) => {
      const { token, user } = await api.login(email, password)
      storeToken(token)
      queryClient.setQueryData(['me'], user)
      // Anything cached under the previous identity must go, or a signed-in
      // user could see the last user's runs for a moment.
      await queryClient.invalidateQueries()
    },
    [queryClient],
  )

  const register = useCallback(
    async (body: Parameters<typeof api.register>[0]) => {
      const { token, user } = await api.register(body)
      storeToken(token)
      queryClient.setQueryData(['me'], user)
    },
    [queryClient],
  )

  const signOut = useCallback(() => {
    storeToken(null)
    queryClient.clear()
  }, [queryClient])

  const value = useMemo<Auth>(
    () => ({
      me: data ?? null,
      loading: isLoading && storedToken() !== null,
      signIn,
      register,
      signOut,
    }),
    [data, isLoading, signIn, register, signOut],
  )

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>
}

export function useAuth(): Auth {
  const ctx = useContext(AuthContext)
  if (!ctx) throw new Error('useAuth must be used inside <AuthProvider>')
  return ctx
}
