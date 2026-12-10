/**
 * The shapes the API actually sends.
 *
 * Written by hand against the Rust handlers rather than generated: the API
 * surface is small, and a generator here would be a build step to maintain
 * for less clarity than these thirty lines.
 */
import type { ErrorCode } from '@/i18n'

export type Role = 'admin' | 'analyst' | 'viewer'
export type SourceKind = 'postgres' | 'files' | 'sheets' | 'rest'
export type SourceStatus = 'ready' | 'unreachable' | 'auth_failed' | 'pending'
export type RunStatus =
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'awaiting_approval'
  | 'step_limit'
  | 'budget_exceeded'
export type ActionStatus = 'pending' | 'approved' | 'rejected' | 'executed' | 'failed' | 'expired'

export interface Me {
  user_id: string
  workspace_id: string
  email: string
  role: Role
  name?: string
  locale?: string
}

/**
 * A new source's configuration.
 *
 * Internally tagged by `kind`, matching `quarry_connectors::SourceConfig`: the
 * kind and the fields it implies travel together, so they cannot disagree.
 */
export type SourceConfigInput =
  | { kind: 'postgres'; url: string; max_connections?: number; schemas?: string[] }
  | { kind: 'files'; root: string; files?: string[] }
  | { kind: 'sheets'; spreadsheet_id: string; api_key?: string; ranges?: string[] }
  | { kind: 'rest'; base_url: string; headers?: Record<string, string> }

export interface Source {
  id: string
  name: string
  kind: SourceKind
  status: SourceStatus
  status_detail?: string
  schema_synced_at?: string
}

export interface ColumnInfo {
  name: string
  data_type: string
  nullable: boolean
  primary_key: boolean
  references_to?: string
  description?: string
  description_vi?: string
  sensitive: boolean
}

export interface TableInfo {
  schema: string
  name: string
  description?: string
  approx_rows?: number
  columns: ColumnInfo[]
}

export type CellValue = string | number | boolean | null

export interface ResultColumn {
  name: string
  kind: 'text' | 'int' | 'float' | 'decimal' | 'bool' | 'date' | 'timestamp' | 'json' | 'null'
}

export interface QueryResult {
  sql?: string
  columns: ResultColumn[]
  rows: CellValue[][]
  truncated: boolean
  elapsed_ms: number
  /** Present when the server knows the full count despite truncating. */
  total_rows?: number
}

export interface ChartSpec {
  kind: 'line' | 'bar' | 'pie' | 'scatter' | 'area'
  x: string
  y: string[]
  title?: string
  stacked?: boolean
}

export interface Usage {
  tokens_in: number
  tokens_out: number
  cached_in: number
}

export interface StepRecord {
  seq: number
  kind: string
  tool?: string
  input?: unknown
  output?: unknown
  error_code?: ErrorCode
  error_params?: Record<string, string>
  error_detail?: string
  duration_ms: number
}

export interface Run {
  id: string
  question: string
  answer?: string
  status: RunStatus
  locale: string
  sql_executed: string[]
  steps: StepRecord[]
  usage: Usage
  cost_usd: number
  latency_ms: number
  model?: string
  error_code?: ErrorCode
  error_params?: Record<string, string>
  created_at: string
}

export interface RunSummary {
  id: string
  question: string
  status: RunStatus
  model?: string
  steps: number
  cost_usd: number
  latency_ms: number
  created_at: string
}

/// A row an approved write produced. Read-only: these are created by the
/// approval endpoint and by nothing else.
export interface AgentOutput {
  id: string
  workspace_id: string
  run_id: string
  /** Which approval let this row exist. */
  action_id: string
  target: string
  row_data: Record<string, unknown>
  created_at: string
}

export interface PendingAction {
  id: string
  run_id: string
  tool: string
  summary: string
  payload: unknown
  status: ActionStatus
  requested_by?: string
  created_at: string
  expires_at: string
  decided_by?: string
  decided_at?: string
  error_code?: ErrorCode
  error_params?: Record<string, string>
  result?: string
}

/** Mirrors `DayUsage` in crates/api/src/routes/usage.rs. Already aggregated
 *  across models by the server, so there is nothing to sum here. */
export interface UsageDay {
  day: string
  runs: number
  tokens_in: number
  tokens_out: number
  cost_usd: number
}

/** Mirrors `ModelUsage`. */
export interface UsageModel {
  model: string
  runs: number
  tokens_in: number
  tokens_out: number
  cost_usd: number
}

/**
 * Mirrors `UsageReport`.
 *
 * Every field in the previous version of this interface was wrong: `days` is
 * the length of the window, not the series, and the series, the totals and
 * the percentiles each live under their own key. `request<UsageReport>()`
 * asserts a shape rather than checking one, so the mismatch could not fail at
 * the type level and reached the browser as `data.days is not iterable`.
 */
export interface UsageReport {
  days: number
  totals: {
    runs: number
    tokens_in: number
    tokens_out: number
    cost_usd: number
    succeeded: number
    failed: number
    cache_hit_tokens: number
  }
  by_day: UsageDay[]
  by_model: UsageModel[]
  latency: { p50_ms: number; p95_ms: number; max_ms: number }
}

/** Agent events, as they arrive over SSE. The `type` tag matches the SSE
 *  event name, which a test on the Rust side asserts. */
export type AgentEvent =
  | { type: 'started'; run_id: string; question: string }
  | { type: 'retrieved'; tables: string[]; how: string; examples: number }
  | { type: 'routed'; model: string; reason: string }
  | { type: 'delta'; text: string }
  | { type: 'thinking'; text: string }
  | { type: 'tool_started'; tool: string; input: unknown }
  | {
      type: 'tool_finished'
      tool: string
      duration_ms: number
      summary: string
      result?: QueryResult
      chart?: ChartSpec | null
    }
  | { type: 'tool_failed'; tool: string; code: ErrorCode; params?: Record<string, string> }
  | { type: 'approval_required'; action_id: string; tool: string; summary: string }
  | {
      type: 'finished'
      status: RunStatus
      answer: string
      cost_usd: number
      latency_ms: number
      usage: Usage
      steps: number
      error_code?: ErrorCode
      error_params?: Record<string, string>
    }
