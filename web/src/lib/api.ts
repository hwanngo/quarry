import type { ApiErrorBody } from '@/i18n'
import type {
  AgentOutput,
  Me,
  SourceConfigInput,
  PendingAction,
  Run,
  RunSummary,
  Source,
  TableInfo,
  UsageReport,
} from './types'

/**
 * The API client.
 *
 * Same-origin: in production the server serves this bundle, and in
 * development Vite proxies. So there is no base URL to configure and no CORS
 * story to get wrong.
 */

const TOKEN_KEY = 'quarry.token'

export function storedToken(): string | null {
  try {
    return localStorage.getItem(TOKEN_KEY)
  } catch {
    return null
  }
}

export function storeToken(token: string | null): void {
  try {
    if (token === null) localStorage.removeItem(TOKEN_KEY)
    else localStorage.setItem(TOKEN_KEY, token)
  } catch {
    // Storage disabled: the session still works, it just will not survive a
    // reload.
  }
}

/**
 * An error carrying the backend's `{ code, params }` rather than a sentence.
 *
 * The frontend owns every sentence, so this type deliberately has no
 * user-facing message: a caller must go through `te()` to show it, which is
 * what keeps en-US and vi-VN in step.
 */
export class ApiError extends Error {
  readonly body: ApiErrorBody
  readonly status: number

  constructor(status: number, body: ApiErrorBody) {
    super(`${body.code} (HTTP ${status})`)
    this.name = 'ApiError'
    this.status = status
    this.body = body
  }

  /** Was this the server telling us to sign in again? */
  get isAuthFailure(): boolean {
    return this.status === 401
  }
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const token = storedToken()
  const headers = new Headers(init.headers)
  if (!headers.has('content-type') && init.body) {
    headers.set('content-type', 'application/json')
  }
  if (token) headers.set('authorization', `Bearer ${token}`)

  const response = await fetch(path, { ...init, headers })

  if (response.status === 204) return undefined as T
  const text = await response.text()
  const parsed: unknown = text ? JSON.parse(text) : null

  if (!response.ok) {
    const body = parsed as ApiErrorBody | null
    throw new ApiError(
      response.status,
      // A proxy or a crash can return a non-JSON body; the code must still
      // be something the UI can look up.
      body && typeof body.code === 'string' ? body : { code: 'INTERNAL' },
    )
  }
  return parsed as T
}

export const api = {
  health: () => request<{ status: string; version: string }>('/health'),

  login: (email: string, password: string) =>
    request<{ token: string; user: Me }>('/api/auth/login', {
      method: 'POST',
      body: JSON.stringify({ email, password }),
    }),

  register: (body: {
    email: string
    password: string
    display_name?: string
    workspace_name?: string
    locale?: string
  }) =>
    request<{ token: string; user: Me }>('/api/auth/register', {
      method: 'POST',
      body: JSON.stringify(body),
    }),

  me: () => request<Me>('/api/me'),

  sources: () => request<Source[]>('/api/sources'),
  source: (id: string) => request<Source>(`/api/sources/${id}`),
  /**
   * The kind lives inside `config`, which is tagged by it — one source of
   * truth, so a request cannot claim to be a Postgres source while carrying
   * a files config.
   */
  createSource: (body: { name: string; config: SourceConfigInput }) =>
    request<Source>('/api/sources', { method: 'POST', body: JSON.stringify(body) }),
  testSource: (id: string) =>
    request<{ ok: boolean; tables?: number }>(`/api/sources/${id}/test`, { method: 'POST' }),
  syncSource: (id: string) =>
    request<{ columns_upserted: number; columns_removed: number; embedded: number }>(
      `/api/sources/${id}/sync`,
      { method: 'POST' },
    ),
  schema: (id: string) => request<TableInfo[]>(`/api/sources/${id}/schema`),
  annotateColumn: (
    id: string,
    table: string,
    column: string,
    body: { description?: string; description_vi?: string; sensitive?: boolean },
  ) =>
    request<void>(
      `/api/sources/${id}/schema/${encodeURIComponent(table)}/${encodeURIComponent(column)}`,
      { method: 'PATCH', body: JSON.stringify(body) },
    ),
  removeSource: (id: string) => request<void>(`/api/sources/${id}`, { method: 'DELETE' }),

  runs: (params?: { status?: string; limit?: number }) => {
    const q = new URLSearchParams()
    if (params?.status) q.set('status', params.status)
    if (params?.limit) q.set('limit', String(params.limit))
    const qs = q.toString()
    return request<RunSummary[]>(`/api/runs${qs ? `?${qs}` : ''}`)
  },
  run: (id: string) => request<Run>(`/api/runs/${id}`),
  cancelRun: (id: string) => request<void>(`/api/runs/${id}/cancel`, { method: 'POST' }),
  feedback: (id: string, body: { verdict: 'good' | 'bad'; comment?: string; corrected_sql?: string }) =>
    request<void>(`/api/runs/${id}/feedback`, { method: 'POST', body: JSON.stringify(body) }),

  actions: () => request<PendingAction[]>('/api/actions'),
  approveAction: (id: string, note?: string) =>
    request<PendingAction>(`/api/actions/${id}/approve`, {
      method: 'POST',
      body: JSON.stringify({ note }),
    }),
  rejectAction: (id: string, reason?: string) =>
    request<PendingAction>(`/api/actions/${id}/reject`, {
      method: 'POST',
      body: JSON.stringify({ reason }),
    }),

  /** What approved writes produced. There is no screen for these yet. */
  outputs: (target?: string) =>
    request<AgentOutput[]>(`/api/outputs${target ? `?target=${encodeURIComponent(target)}` : ''}`),

  usage: (days = 30) => request<UsageReport>(`/api/usage?days=${days}`),
}

/** The URL the run export lives at, for an anchor rather than a fetch: the
 *  browser's own download is better than anything we would build. */
export function exportUrl(runId: string): string {
  return `/api/runs/${runId}/export`
}
