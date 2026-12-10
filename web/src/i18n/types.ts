/**
 * The dictionary shape.
 *
 * Written out rather than inferred from en-US, so that adding a key to one
 * language and forgetting the other is a type error at the point of the
 * mistake instead of a runtime fallback to English.
 */
/**
 * The singular form of a counted phrase, where the locale has one.
 *
 * Optional, and deliberately NOT part of the `Record` above: every key in
 * that Record is required in both dictionaries, which is what makes a missing
 * translation a compile error. A singular is different — Vietnamese has none
 * to give, and demanding one would mean writing the plural twice to satisfy
 * the type. `plural()` falls back to the `other` form when a locale omits it.
 */
type SingularForms<K extends string> = Partial<Record<K, string>>

export interface Dictionary {
  app: Record<'name' | 'tagline', string>
  nav: Record<
    | 'ask' | 'sources' | 'runs' | 'approvals' | 'usage' | 'signOut'
    | 'theme' | 'themeDark' | 'themeLight' | 'language',
    string
  >
  auth: Record<
    | 'signIn' | 'signUp' | 'email' | 'password' | 'displayName' | 'workspace'
    | 'signingIn' | 'badCredentials' | 'passwordTooShort' | 'registrationClosed'
    | 'noAccount' | 'haveAccount',
    string
  >
  ask: Record<
    | 'placeholder' | 'send' | 'cancel' | 'cancelling' | 'thinking'
    | 'newConversation' | 'source' | 'pickSource' | 'emptyTitle' | 'emptyBody'
    | 'examples' | 'sql' | 'rows' | 'chart' | 'trace' | 'copySql' | 'copied'
    | 'correctSql' | 'correctSqlHelp' | 'saveCorrection' | 'helpful'
    | 'notHelpful' | 'feedbackThanks' | 'rowCount' | 'rowCountAll'
    | 'truncatedWarning' | 'noRows',
    string
  > &
    SingularForms<'rowCountOne' | 'rowCountAllOne'>
  trace: Record<
    | 'started' | 'retrieved' | 'retrievedDetail' | 'routed' | 'routedDetail'
    | 'toolStarted' | 'toolFinished' | 'toolFailed' | 'repaired'
    | 'approvalRequired' | 'answer' | 'finished' | 'tokens' | 'cost'
    | 'elapsed' | 'cached' | 'steps',
    string
  >
  /** Keyed by the backend's stable snake_case routing reasons. */
  routingReason: Record<
    'default' | 'many_tables' | 'long_question' | 'analytical_phrasing' | 'escalated' | 'pinned',
    string
  >
  retrievalHow: Record<'whole_schema' | 'vector' | 'lexical', string>
  sources: Record<
    | 'title' | 'add' | 'kind' | 'name' | 'status' | 'lastSynced' | 'neverSynced'
    | 'test' | 'sync' | 'syncing' | 'remove' | 'removeConfirm' | 'schema'
    | 'tables' | 'columns' | 'describe' | 'describePlaceholder'
    | 'descriptionHelp' | 'sensitive' | 'sensitiveOn' | 'sensitiveOff'
    | 'primaryKey' | 'nullable' | 'rowsApprox' | 'rowsUnknown' | 'emptyTitle'
    | 'emptyBody',
    string
  > &
    SingularForms<'rowsApproxOne'>
  sourceKind: Record<'postgres' | 'files' | 'sheets' | 'rest', string>
  sourceStatus: Record<'ready' | 'unreachable' | 'auth_failed' | 'pending', string>
  runs: Record<
    | 'title' | 'question' | 'when' | 'model' | 'steps' | 'cost' | 'latency'
    | 'status' | 'filterAll' | 'export' | 'emptyTitle' | 'emptyBody',
    string
  >
  runStatus: Record<
    | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'awaiting_approval'
    | 'step_limit' | 'budget_exceeded',
    string
  >
  approvals: Record<
    | 'title' | 'subtitle' | 'pending' | 'requestedBy' | 'expires' | 'expired'
    | 'payload' | 'approve' | 'reject' | 'note' | 'notePlaceholder'
    | 'approveConfirm' | 'approved' | 'rejected' | 'failed' | 'emptyTitle'
    | 'emptyBody' | 'decidedBy',
    string
  >
  usage: Record<
    | 'title' | 'window' | 'questions' | 'cost' | 'p50' | 'p95' | 'p95Help'
    | 'costOverTime' | 'byModel' | 'noData',
    string
  >
  chart: Record<'noChart' | 'download', string>
  common: Record<
    | 'loading' | 'retry' | 'save' | 'cancel' | 'close' | 'confirm' | 'search'
    | 'none' | 'yes' | 'no' | 'optional' | 'errorTitle',
    string
  >
  /** Shown by the error boundary when a screen throws while rendering. */
  crash: Record<'title' | 'body' | 'bodyWithNav' | 'detail' | 'reload', string>
  /** Keyed by the backend's stable SCREAMING_SNAKE error codes. */
  error: Record<ErrorCode, string>
}

/**
 * Every code `quarry_core::ErrorCode` can send.
 *
 * Kept in step with the Rust enum by a test that reads `crates/core/src/
 * error.rs` — not by discipline, which is how these drift.
 */
export type ErrorCode =
  | 'CONFIG_INVALID'
  | 'MODEL_NOT_CONFIGURED'
  | 'MISSING_API_KEY'
  | 'PROVIDER_UNAVAILABLE'
  | 'PROVIDER_RATE_LIMITED'
  | 'PROVIDER_BAD_RESPONSE'
  | 'CONTEXT_WINDOW_EXCEEDED'
  | 'TOKEN_BUDGET_EXCEEDED'
  | 'MODEL_SAID_NOTHING'
  | 'BLOCKED_BY_HOOK'
  | 'HOOK_FAILED'
  | 'SQL_PARSE_FAILED'
  | 'SQL_MULTIPLE_STATEMENTS'
  | 'SQL_WRITE_BLOCKED'
  | 'SQL_FUNCTION_BLOCKED'
  | 'SQL_TABLE_NOT_ALLOWED'
  | 'SQL_COLUMN_SENSITIVE'
  | 'SQL_TIMEOUT'
  | 'SQL_ROW_LIMIT_EXCEEDED'
  | 'SOURCE_NOT_FOUND'
  | 'SOURCE_UNREACHABLE'
  | 'SOURCE_AUTH_FAILED'
  | 'QUERY_FAILED'
  | 'FILE_NOT_FOUND'
  | 'FILE_FORMAT_UNSUPPORTED'
  | 'STEP_LIMIT_REACHED'
  | 'TOOL_NOT_FOUND'
  | 'TOOL_INPUT_INVALID'
  | 'TOOL_DENIED'
  | 'APPROVAL_REQUIRED'
  | 'APPROVAL_REJECTED'
  | 'APPROVAL_EXPIRED'
  | 'RUN_CANCELLED'
  | 'WALL_CLOCK_EXCEEDED'
  | 'WRITE_TARGET_NOT_ALLOWED'
  | 'WRITE_TOO_LARGE'
  | 'WRITE_NOT_SUPPORTED'
  | 'NO_SCHEMA_INDEXED'
  | 'UNAUTHORIZED'
  | 'FORBIDDEN'
  | 'NOT_FOUND'
  | 'CONFLICT'
  | 'VALIDATION_FAILED'
  | 'RATE_LIMITED'
  | 'INTERNAL'

export type Locale = 'en-US' | 'vi-VN'
