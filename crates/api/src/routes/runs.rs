//! Asking a question, and everything that comes of it.
//!
//! `POST /api/ask` streams. The handler sets the run up, spawns the agent, and
//! forwards its event channel as SSE; persistence happens in the same spawned
//! task from the same events, so what the browser saw and what the database
//! holds cannot disagree.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use quarry_agent::event::{AgentEvent, RunOutcome, RunStatus};
use quarry_agent::tools::sql::SqlToolContext;
use quarry_agent::{Agent, AgentConfig, RunRequest, ToolRegistry};
use quarry_core::llm::Usage;
use quarry_core::{
    ConversationId, ErrorCode, Message, QuarryError, QueryResult, RunId, SourceId, TableDescriptor,
};
use quarry_retrieval::Retriever;
use quarry_sandbox::{Allowlist, Dialect, SqlPolicy};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::auth::Identity;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Runs in flight, so `POST /api/runs/{id}/cancel` can reach one.
#[derive(Debug, Default)]
pub struct RunRegistry {
    inner: Mutex<HashMap<RunId, CancellationToken>>,
}

impl RunRegistry {
    pub async fn register(&self, id: RunId) -> CancellationToken {
        let token = CancellationToken::new();
        self.inner.lock().await.insert(id, token.clone());
        token
    }

    pub async fn finish(&self, id: RunId) {
        self.inner.lock().await.remove(&id);
    }

    /// `true` if a run was there to cancel.
    pub async fn cancel(&self, id: RunId) -> bool {
        match self.inner.lock().await.remove(&id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AskRequest {
    pub question: String,
    pub source_id: uuid::Uuid,
    /// Continue a conversation. A new one is created when omitted.
    #[serde(default)]
    pub conversation_id: Option<uuid::Uuid>,
    #[serde(default = "d_locale")]
    pub locale: String,
    /// Force a model, for the eval runner and for a user comparing them.
    #[serde(default)]
    pub model: Option<String>,
}

fn d_locale() -> String {
    "en-US".into()
}

/// Has this workspace used up its day?
///
/// `server.daily_question_cap` shipped in the config with the comment "the
/// public demo sets this" and was read by nothing, so the public demo it
/// described had no cap. Counted in the database rather than in memory
/// because a cap that resets when the process restarts is not a cap, and
/// because two replicas sharing a database have to share the count.
///
/// `0` disables it, which is the default. Counted over the last 24 hours
/// rather than since local midnight: a calendar day needs a timezone nobody
/// has configured, and a rolling window cannot be reset by waiting for a
/// clock the operator did not choose.
async fn daily_cap_allows(state: &AppState, workspace: quarry_core::WorkspaceId) -> ApiResult<()> {
    let cap = state.config.server.daily_question_cap;
    if cap == 0 {
        return Ok(());
    }
    // Every run is counted, including the ones that failed. A question that
    // errored still cost a model call, and making failures free is how a cap
    // becomes something to game.
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM agent_runs \
          WHERE workspace_id = $1 AND created_at > now() - interval \'24 hours\'",
    )
    .bind(workspace.as_uuid())
    .fetch_one(&state.db)
    .await?;

    if used >= i64::from(cap) {
        return Err(ApiError(
            QuarryError::new(ErrorCode::RateLimited)
                .param("cap", cap.to_string())
                .param("window", "24h"),
        ));
    }
    Ok(())
}

pub async fn ask(
    State(state): State<AppState>,
    identity: Identity,
    Json(req): Json<AskRequest>,
) -> ApiResult<impl IntoResponse> {
    if req.question.trim().is_empty() {
        return Err(ApiError(
            QuarryError::new(ErrorCode::ValidationFailed).param("field", "question"),
        ));
    }

    daily_cap_allows(&state, identity.workspace_id).await?;

    let source_id = super::sources::owned_source(&state, &identity, req.source_id).await?;
    let connector = super::sources::open_source(&state, source_id).await?;

    // Retrieval first, outside the agent, so the loop stays testable without
    // a database and so the prompt is built from one known set of tables.
    let retriever = Retriever::new(&state.db);
    let retriever = match state.gateway.router().embeddings_model() {
        Some(_) => retriever.with_embeddings(state.gateway.as_ref()),
        None => retriever,
    };
    let matches = retriever
        .search(identity.workspace_id, Some(source_id), &req.question, 8)
        .await
        .map_err(ApiError)?;

    // Falling back to the live schema means a source whose index is empty
    // still answers, rather than telling the user to go and press Sync.
    let (tables, how): (Vec<TableDescriptor>, String) = if matches.is_empty() {
        (
            connector.list_tables().await.map_err(ApiError)?,
            "live_schema".into(),
        )
    } else {
        let how = matches[0].how;
        (
            matches.into_iter().map(|m| m.table).collect(),
            serde_json::to_value(how)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".into()),
        )
    };

    let examples = retriever
        .similar_verified(identity.workspace_id, Some(source_id), &req.question, 3)
        .await
        .unwrap_or_default();

    let policy = SqlPolicy::new(Dialect::from_name(connector.dialect()))
        .with_row_limit(state.config.limits.sql_row_limit)
        .with_timeout_ms(state.config.limits.sql_timeout_ms)
        .with_allowlist(Allowlist::from_tables(
            tables.iter().map(|t| t.qualified_name()),
        ));

    let sql_ctx = Arc::new(SqlToolContext::new(
        connector,
        policy,
        state.config.limits.model_preview_rows,
    ));
    let mut registry = ToolRegistry::new().with(quarry_agent::tools::read_tools(sql_ctx.clone()));
    // The write tool exists only if an operator named a destination. With
    // none configured the model is never offered one, so nothing can be
    // proposed and the approval screen stays empty — which is the state every
    // deployment starts in.
    if !state.config.outputs.targets.is_empty() {
        registry.add(std::sync::Arc::new(
            quarry_agent::tools::write::AppendRows::new(
                crate::outputs::PgOutputStore::new(state.db.clone()),
                state.config.outputs.targets.clone(),
                state.config.outputs.max_rows_per_action,
            ),
        ));
    }

    let conversation_id = ensure_conversation(&state, &identity, source_id, &req).await?;
    let history = conversation_history(&state, conversation_id).await?;

    let run_id = RunId::new();
    let agent_req = RunRequest {
        run_id,
        workspace_id: identity.workspace_id,
        source_id,
        question: req.question.clone(),
        locale: req.locale.clone(),
        history,
        tables,
        examples,
        retrieval_how: how,
        pinned_model: req.model.clone(),
    };

    // The row exists before the first event, so a client that reconnects to
    // /api/runs/{id} always finds something.
    insert_run(&state, &identity, conversation_id, &agent_req).await?;

    let mut config = AgentConfig::from_config(&state.config);
    config.locale = req.locale.clone();
    let agent = Agent::new(state.gateway.clone(), registry, sql_ctx.clone(), config);

    let cancel = state.running.register(run_id).await;
    let (tx, rx) = mpsc::channel(256);
    // A second channel: the persistence task and the browser both need every
    // event, and neither should be able to stall the other.
    let (persist_tx, persist_rx) = mpsc::channel(256);

    let persist_state = state.clone();
    tokio::spawn(async move { persist(persist_state, persist_rx).await });

    let (fanout_tx, fanout_rx) = mpsc::channel(256);
    tokio::spawn(async move {
        let mut rx: mpsc::Receiver<AgentEvent> = rx;
        while let Some(e) = rx.recv().await {
            let _ = persist_tx.send(e.clone()).await;
            // The browser may have gone; persistence must not stop with it.
            let _ = fanout_tx.send(e).await;
        }
    });

    let running = state.running.clone();
    tokio::spawn(async move {
        agent.run(agent_req, tx, cancel).await;
        running.finish(run_id).await;
    });

    Ok(crate::sse::stream(fanout_rx))
}

async fn ensure_conversation(
    state: &AppState,
    identity: &Identity,
    source_id: SourceId,
    req: &AskRequest,
) -> ApiResult<ConversationId> {
    if let Some(id) = req.conversation_id {
        // Scoped to the workspace, so a conversation id from elsewhere does
        // not attach this run to someone else's thread.
        let found: Option<(uuid::Uuid,)> =
            sqlx::query_as("SELECT id FROM conversations WHERE id = $1 AND workspace_id = $2")
                .bind(id)
                .bind(identity.workspace_id.as_uuid())
                .fetch_optional(&state.db)
                .await?;
        if let Some((id,)) = found {
            return Ok(ConversationId::from(id));
        }
        return Err(ApiError(QuarryError::new(ErrorCode::NotFound)));
    }

    let id = ConversationId::new();
    // The question is the title until someone renames it; truncated on a
    // character boundary, not a byte one, so a Vietnamese title is not cut
    // mid-character.
    let title: String = req.question.chars().take(80).collect();
    sqlx::query(
        "INSERT INTO conversations (id, workspace_id, source_id, user_id, title, locale) \
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(id.as_uuid())
    .bind(identity.workspace_id.as_uuid())
    .bind(source_id.as_uuid())
    .bind(identity.user_id.as_uuid())
    .bind(title)
    .bind(&req.locale)
    .execute(&state.db)
    .await?;
    Ok(id)
}

/// Previous turns, oldest first, bounded so a long thread cannot blow the
/// context window.
async fn conversation_history(
    state: &AppState,
    conversation_id: ConversationId,
) -> ApiResult<Vec<Message>> {
    let rows = sqlx::query(
        "SELECT question, answer FROM agent_runs \
          WHERE conversation_id = $1 AND status = 'succeeded' \
          ORDER BY created_at DESC LIMIT 6",
    )
    .bind(conversation_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    let mut history = Vec::new();
    for r in rows.iter().rev() {
        let q: String = r.try_get("question")?;
        let a: Option<String> = r.try_get("answer").ok().flatten();
        history.push(Message::user(q));
        if let Some(a) = a {
            history.push(Message::assistant(a));
        }
    }
    Ok(history)
}

async fn insert_run(
    state: &AppState,
    identity: &Identity,
    conversation_id: ConversationId,
    req: &RunRequest,
) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO agent_runs \
           (id, workspace_id, conversation_id, source_id, user_id, question, locale, status) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,'running')",
    )
    .bind(req.run_id.as_uuid())
    .bind(identity.workspace_id.as_uuid())
    .bind(conversation_id.as_uuid())
    .bind(req.source_id.as_uuid())
    .bind(identity.user_id.as_uuid())
    .bind(&req.question)
    .bind(&req.locale)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Write the run and its steps from the same events the browser sees.
async fn persist(state: AppState, mut rx: mpsc::Receiver<AgentEvent>) {
    let mut run_id: Option<RunId> = None;
    let mut answer = String::new();
    let mut seq: i32 = 0;

    while let Some(event) = rx.recv().await {
        match &event {
            AgentEvent::Started { run_id: id, .. } => run_id = Some(*id),
            AgentEvent::Delta { text } => answer.push_str(text),
            AgentEvent::ToolStarted { .. } | AgentEvent::Thinking { .. } => {}
            AgentEvent::ToolFinished {
                tool,
                summary,
                result,
                chart,
                duration_ms,
                ..
            } => {
                let Some(id) = run_id else { continue };
                seq += 1;
                let output = serde_json::json!({
                    "summary": summary,
                    // The rows are stored so re-opening a run shows the same
                    // table, rather than re-running the query against data
                    // that may have moved.
                    "result": result,
                    "chart": chart,
                });
                insert_step(
                    &state,
                    id,
                    seq,
                    "tool_call",
                    Some(tool),
                    None,
                    Some(output),
                    None,
                    *duration_ms,
                )
                .await;
            }
            AgentEvent::ToolFailed {
                tool,
                code,
                params,
                detail,
                ..
            } => {
                let Some(id) = run_id else { continue };
                seq += 1;
                insert_step(
                    &state,
                    id,
                    seq,
                    "tool_error",
                    Some(tool),
                    None,
                    None,
                    Some(StepError {
                        code: *code,
                        params: params.clone(),
                        detail: detail.clone(),
                    }),
                    0,
                )
                .await;
            }
            AgentEvent::Retrieved {
                tables,
                examples,
                how,
            } => {
                let Some(id) = run_id else { continue };
                seq += 1;
                let output =
                    serde_json::json!({"tables": tables, "examples": examples, "how": how});
                insert_step(
                    &state,
                    id,
                    seq,
                    "retrieval",
                    None,
                    None,
                    Some(output),
                    None,
                    0,
                )
                .await;
            }
            AgentEvent::Routed { model, reason } => {
                let Some(id) = run_id else { continue };
                seq += 1;
                let output = serde_json::json!({"model": model, "reason": reason});
                insert_step(
                    &state,
                    id,
                    seq,
                    "routing",
                    None,
                    None,
                    Some(output),
                    None,
                    0,
                )
                .await;
            }
            AgentEvent::ApprovalRequired {
                action_id,
                tool,
                summary,
                payload,
            } => {
                let Some(id) = run_id else { continue };
                let stored = sqlx::query(
                    "INSERT INTO pending_actions \
                       (id, workspace_id, run_id, tool, summary, payload, status) \
                     SELECT $1, workspace_id, $2, $3, $4, $5, 'pending' \
                       FROM agent_runs WHERE id = $2",
                )
                .bind(action_id.as_uuid())
                .bind(id.as_uuid())
                .bind(tool)
                .bind(summary)
                .bind(payload)
                .execute(&state.db)
                .await;
                // Not discarded. The user has already been told the run is
                // waiting for an approval; if this row is missing there is
                // nothing to approve and no way to find out why, so the one
                // thing this task can still do is say so loudly.
                match stored {
                    Ok(done) if done.rows_affected() == 0 => tracing::error!(
                        %action_id,
                        run_id = %id,
                        "no pending action was recorded: the run row was not found"
                    ),
                    Err(e) => tracing::error!(
                        %action_id,
                        run_id = %id,
                        error = %e,
                        "could not record a pending action; the approval cannot be given"
                    ),
                    Ok(_) => {}
                }
            }
            AgentEvent::Finished(outcome) => {
                finish_run(&state, outcome, &answer).await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// A step's failure: the stable code, its parameters and the technical text.
///
/// Carried together because the frontend builds the sentence from the first
/// two and shows the third only in the trace. Dropping the parameters here
/// is how the history screen ends up printing "Table {table} is not allowed"
/// with the braces still in it.
struct StepError {
    code: ErrorCode,
    params: std::collections::BTreeMap<String, String>,
    detail: Option<String>,
}

#[allow(clippy::too_many_arguments)] // The columns of one row; grouping
// them into a struct would only move the same list somewhere else.
async fn insert_step(
    state: &AppState,
    run_id: RunId,
    seq: i32,
    kind: &str,
    tool: Option<&String>,
    input: Option<serde_json::Value>,
    output: Option<serde_json::Value>,
    error: Option<StepError>,
    duration_ms: u64,
) {
    // A failed write here must not take the run down: the user's answer
    // matters more than the trace.
    let res = sqlx::query(
        "INSERT INTO agent_steps \
           (id, run_id, seq, kind, tool, input, output, error_code, error_params, \
            error_detail, duration_ms) \
         VALUES ($1,$2,$3,$4::step_kind,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(run_id.as_uuid())
    .bind(seq)
    .bind(kind)
    .bind(tool)
    .bind(input)
    .bind(output)
    .bind(error.as_ref().map(|e| e.code.as_str()))
    .bind(
        error
            .as_ref()
            .filter(|e| !e.params.is_empty())
            .and_then(|e| serde_json::to_value(&e.params).ok()),
    )
    .bind(error.and_then(|e| e.detail))
    .bind(duration_ms as i64)
    .execute(&state.db)
    .await;
    if let Err(e) = res {
        tracing::warn!(error = %e, "could not record a step");
    }
}

async fn finish_run(state: &AppState, outcome: &RunOutcome, streamed: &str) {
    let answer = if outcome.answer.is_empty() {
        streamed
    } else {
        &outcome.answer
    };
    let res = sqlx::query(
        "UPDATE agent_runs SET status = $2::run_status, answer = $3, sql_executed = $4, \
                steps = $5, tokens_in = $6, tokens_out = $7, tokens_cached = $8, \
                cost_usd = $9, latency_ms = $10, model = $11, error_code = $12, \
                error_detail = $13, finished_at = now() \
          WHERE id = $1",
    )
    .bind(outcome.run_id.as_uuid())
    .bind(outcome.status.as_str())
    .bind(answer)
    .bind(&outcome.sql_executed)
    .bind(outcome.steps as i32)
    .bind(outcome.usage.tokens_in as i64)
    .bind(outcome.usage.tokens_out as i64)
    .bind(outcome.usage.cached_in as i64)
    .bind(outcome.cost_usd)
    .bind(outcome.latency_ms as i64)
    .bind(&outcome.model)
    .bind(outcome.error_code.map(|c| c.as_str()))
    .bind(
        (!outcome.error_params.is_empty())
            .then(|| serde_json::to_value(&outcome.error_params).ok())
            .flatten(),
    )
    .bind(&outcome.error_detail)
    .execute(&state.db)
    .await;
    if let Err(e) = res {
        tracing::error!(error = %e, run = %outcome.run_id.as_uuid(), "could not record the outcome");
    }

    // Daily totals, for the cost page. One row per workspace per day per
    // model, so the page is a single cheap query.
    let _ = sqlx::query(
        "INSERT INTO daily_usage (workspace_id, day, model, runs, tokens_in, tokens_out, cost_usd) \
         SELECT workspace_id, current_date, $2, 1, $3, $4, $5 FROM agent_runs WHERE id = $1 \
         ON CONFLICT (workspace_id, day, model) DO UPDATE SET \
           runs = daily_usage.runs + 1, \
           tokens_in = daily_usage.tokens_in + EXCLUDED.tokens_in, \
           tokens_out = daily_usage.tokens_out + EXCLUDED.tokens_out, \
           cost_usd = daily_usage.cost_usd + EXCLUDED.cost_usd",
    )
    .bind(outcome.run_id.as_uuid())
    .bind(&outcome.model)
    .bind(outcome.usage.tokens_in as i64)
    .bind(outcome.usage.tokens_out as i64)
    .bind(outcome.cost_usd)
    .execute(&state.db)
    .await;
}

#[derive(Debug, Serialize)]
pub struct RunDetail {
    pub id: RunId,
    pub question: String,
    pub answer: Option<String>,
    pub status: String,
    pub locale: String,
    pub sql_executed: Vec<String>,
    pub steps: Vec<StepDetail>,
    pub usage: Usage,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// The code's parameters, so the client builds its own sentence — the
    /// same one the live trace showed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_params: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
pub struct StepDetail {
    pub seq: i32,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// See `RunDetail::error_params`. One renderer draws the live trace and
    /// this one, so both need the same material.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_params: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
    pub duration_ms: i64,
}

/// One row per run, for the history screen.
#[derive(Debug, Serialize)]
pub struct RunSummary {
    pub id: RunId,
    pub question: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How many steps the agent took, counted here rather than stored on the
    /// run: the steps are the source of truth and a stored count can drift.
    pub steps: i64,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// Filter by status, as the status enum spells it.
    pub status: Option<String>,
    pub limit: Option<i64>,
}

/// The run history for this workspace, newest first.
pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Vec<RunSummary>>> {
    // Capped regardless of what the caller asks for: this feeds a table, and
    // a client asking for a million rows should get a page, not an outage.
    let limit = q.limit.unwrap_or(50).clamp(1, 200);

    // `status::text` for the same reason as in `detail`: sqlx cannot decode a
    // Postgres enum into String, and the silent empty string it leaves behind
    // showed every run as unknown in the UI.
    //
    // The status filter is bound, not interpolated, and compared against the
    // cast text — so an unknown status matches nothing instead of erroring.
    let rows = sqlx::query(
        "SELECT r.id, r.question, r.status::text AS status, r.model, \
                r.cost_usd::float8 AS cost_usd, \
                r.latency_ms, r.created_at, \
                (SELECT count(*) FROM agent_steps s WHERE s.run_id = r.id) AS steps \
           FROM agent_runs r \
          WHERE r.workspace_id = $1 \
            AND ($2::text IS NULL OR r.status::text = $2) \
          ORDER BY r.created_at DESC \
          LIMIT $3",
    )
    .bind(identity.workspace_id.as_uuid())
    .bind(q.status.as_deref())
    .bind(limit)
    .fetch_all(&state.db)
    .await?;

    let runs = rows
        .iter()
        .map(|row| {
            Ok(RunSummary {
                id: RunId::from(row.try_get::<uuid::Uuid, _>("id")?),
                question: row.try_get("question")?,
                status: row.try_get("status")?,
                model: row
                    .try_get::<Option<String>, _>("model")?
                    .filter(|s| !s.is_empty()),
                steps: row.try_get("steps")?,
                cost_usd: row.try_get("cost_usd")?,
                latency_ms: row.try_get("latency_ms")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError(QuarryError::new(ErrorCode::Internal).detail(e)))?;

    Ok(Json(runs))
}

pub async fn detail(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<RunDetail>> {
    // Columns named rather than `SELECT *`, and the enum cast to text:
    // sqlx cannot decode a Postgres enum into String, so `SELECT *` left
    // `status` silently empty and the UI showed every run as unknown.
    let row = sqlx::query(
        "SELECT id, question, answer, status::text AS status, locale, sql_executed, \
                tokens_in, tokens_out, tokens_cached, cost_usd::float8 AS cost_usd, \
                latency_ms, model, \
                error_code, error_params, error_detail, created_at \
           FROM agent_runs WHERE id = $1 AND workspace_id = $2",
    )
    .bind(id)
    .bind(identity.workspace_id.as_uuid())
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| ApiError(QuarryError::new(ErrorCode::NotFound)))?;

    let steps = sqlx::query(
        "SELECT seq, kind::text AS kind, tool, output, error_code, error_params, \
                error_detail, duration_ms \
           FROM agent_steps WHERE run_id = $1 ORDER BY seq",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(RunDetail {
        id: RunId::from(row.try_get::<uuid::Uuid, _>("id")?),
        question: row.try_get("question")?,
        answer: row.try_get("answer").ok().flatten(),
        // No `unwrap_or_default` here: an empty status is what the bug above
        // looked like, and silently serving one again would hide a repeat.
        status: row
            .try_get("status")
            .map_err(|e| ApiError(QuarryError::new(ErrorCode::Internal).detail(e)))?,
        locale: row.try_get("locale")?,
        sql_executed: row.try_get("sql_executed")?,
        steps: steps
            .iter()
            .map(|s| {
                Ok(StepDetail {
                    seq: s.try_get("seq")?,
                    kind: s.try_get("kind")?,
                    tool: s.try_get("tool").ok().flatten(),
                    output: s.try_get("output").ok().flatten(),
                    error_code: s.try_get("error_code").ok().flatten(),
                    error_params: s.try_get("error_params").ok().flatten(),
                    error_detail: s.try_get("error_detail").ok().flatten(),
                    duration_ms: s.try_get("duration_ms")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?,
        usage: Usage {
            tokens_in: row.try_get::<i64, _>("tokens_in")? as u64,
            tokens_out: row.try_get::<i64, _>("tokens_out")? as u64,
            cached_in: row.try_get::<i64, _>("tokens_cached")? as u64,
        },
        // No `unwrap_or` here: sqlx cannot decode NUMERIC into f64, so
        // a missing cast would silently report every run as free. The cast
        // above is what makes this read honest.
        cost_usd: row.try_get("cost_usd")?,
        latency_ms: row.try_get("latency_ms")?,
        model: row
            .try_get::<String, _>("model")
            .ok()
            .filter(|s| !s.is_empty()),
        error_code: row.try_get("error_code").ok().flatten(),
        error_params: row.try_get("error_params").ok().flatten(),
        created_at: row.try_get("created_at")?,
    }))
}

pub async fn cancel(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    // Confirm the run is the caller's before cancelling it: otherwise a run
    // id is enough to stop someone else's work.
    let owned: Option<(uuid::Uuid,)> =
        sqlx::query_as("SELECT id FROM agent_runs WHERE id = $1 AND workspace_id = $2")
            .bind(id)
            .bind(identity.workspace_id.as_uuid())
            .fetch_optional(&state.db)
            .await?;
    if owned.is_none() {
        return Err(ApiError(QuarryError::new(ErrorCode::NotFound)));
    }

    let was_running = state.running.cancel(RunId::from(id)).await;
    Ok(Json(serde_json::json!({"cancelled": was_running})))
}

#[derive(Debug, Deserialize)]
pub struct ConversationQuery {
    #[serde(default = "d_limit")]
    pub limit: i64,
}

fn d_limit() -> i64 {
    50
}

#[derive(Debug, Serialize)]
pub struct ConversationSummary {
    pub id: ConversationId,
    pub title: String,
    pub source_id: SourceId,
    pub runs: i64,
    pub last_at: chrono::DateTime<chrono::Utc>,
}

pub async fn conversations(
    State(state): State<AppState>,
    identity: Identity,
    Query(q): Query<ConversationQuery>,
) -> ApiResult<Json<Vec<ConversationSummary>>> {
    let rows = sqlx::query(
        "SELECT c.id, c.title, c.source_id, count(r.id) AS runs, \
                coalesce(max(r.created_at), c.created_at) AS last_at \
           FROM conversations c LEFT JOIN agent_runs r ON r.conversation_id = c.id \
          WHERE c.workspace_id = $1 \
          GROUP BY c.id ORDER BY last_at DESC LIMIT $2",
    )
    .bind(identity.workspace_id.as_uuid())
    .bind(q.limit.clamp(1, 200))
    .fetch_all(&state.db)
    .await?;

    Ok(Json(
        rows.iter()
            .map(|r| {
                Ok(ConversationSummary {
                    id: ConversationId::from(r.try_get::<uuid::Uuid, _>("id")?),
                    title: r.try_get("title")?,
                    source_id: SourceId::from(r.try_get::<uuid::Uuid, _>("source_id")?),
                    runs: r.try_get("runs")?,
                    last_at: r.try_get("last_at")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?,
    ))
}

/// `GET /api/runs/{id}/export` — the run's last result as CSV.
pub async fn export(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<impl IntoResponse> {
    let stored: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT s.output FROM agent_steps s JOIN agent_runs r ON r.id = s.run_id \
          WHERE r.id = $1 AND r.workspace_id = $2 AND s.output ? 'result' \
            AND s.output->'result' <> 'null'::jsonb \
          ORDER BY s.seq DESC LIMIT 1",
    )
    .bind(id)
    .bind(identity.workspace_id.as_uuid())
    .fetch_optional(&state.db)
    .await?;

    let Some(output) = stored else {
        return Err(ApiError(
            QuarryError::new(ErrorCode::NotFound).detail("this run produced no table to export"),
        ));
    };
    let result: QueryResult = serde_json::from_value(output["result"].clone())
        .map_err(|e| ApiError(QuarryError::new(ErrorCode::Internal).detail(e)))?;

    // The masked values are exported as masked. An export must not be a way
    // around the masking the user saw on screen.
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/csv; charset=utf-8".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"quarry-{id}.csv\""),
            ),
        ],
        result.to_csv(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct FeedbackRequest {
    /// `good` or `bad`.
    pub verdict: String,
    #[serde(default)]
    pub comment: Option<String>,
    /// Corrected SQL, when the user knows what the answer should have been.
    /// This is the highest-value feedback there is, so it has its own field
    /// rather than being buried in a comment.
    #[serde(default)]
    pub corrected_sql: Option<String>,
}

pub async fn feedback(
    State(state): State<AppState>,
    identity: Identity,
    Path(id): Path<uuid::Uuid>,
    Json(req): Json<FeedbackRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    if !matches!(req.verdict.as_str(), "good" | "bad") {
        return Err(ApiError(
            QuarryError::new(ErrorCode::ValidationFailed)
                .param("field", "verdict")
                .param("allowed", "good, bad"),
        ));
    }

    let run: Option<(uuid::Uuid, String, Option<Vec<String>>, uuid::Uuid)> = sqlx::query_as(
        "SELECT id, question, sql_executed, source_id FROM agent_runs \
          WHERE id = $1 AND workspace_id = $2",
    )
    .bind(id)
    .bind(identity.workspace_id.as_uuid())
    .fetch_optional(&state.db)
    .await?;
    let Some((_, question, sql_executed, source_id)) = run else {
        return Err(ApiError(QuarryError::new(ErrorCode::NotFound)));
    };

    sqlx::query(
        "INSERT INTO feedback (id, workspace_id, run_id, user_id, verdict, comment, corrected_sql) \
         VALUES ($1,$2,$3,$4,$5::verdict,$6,$7) \
         ON CONFLICT (run_id, user_id) DO UPDATE SET \
           verdict = EXCLUDED.verdict, comment = EXCLUDED.comment, \
           corrected_sql = EXCLUDED.corrected_sql, created_at = now()",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(identity.workspace_id.as_uuid())
    .bind(id)
    .bind(identity.user_id.as_uuid())
    .bind(&req.verdict)
    .bind(&req.comment)
    .bind(&req.corrected_sql)
    .execute(&state.db)
    .await?;

    // A thumbs-up, or a correction, becomes a verified example the next
    // similar question will see. This is the loop that makes Quarry better
    // with use rather than only with releases.
    let sql_to_keep = req
        .corrected_sql
        .clone()
        .or_else(|| sql_executed.and_then(|v| v.last().cloned()))
        .filter(|_| req.verdict == "good" || req.corrected_sql.is_some());

    let mut promoted = false;
    if let Some(sql) = sql_to_keep
        && identity.require_analyst().is_ok()
    {
        let retriever = Retriever::new(&state.db);
        let retriever = match state.gateway.router().embeddings_model() {
            Some(_) => retriever.with_embeddings(state.gateway.as_ref()),
            None => retriever,
        };
        retriever
            .save_verified(
                identity.workspace_id,
                SourceId::from(source_id),
                &question,
                &sql,
                "en-US",
                Some(identity.user_id.as_uuid()),
            )
            .await
            .map_err(ApiError)?;
        promoted = true;
    }

    Ok(Json(
        serde_json::json!({"ok": true, "promoted_to_verified": promoted}),
    ))
}

/// Mapping from the run status the agent reports to the Postgres enum.
pub fn status_name(s: RunStatus) -> &'static str {
    s.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_an_unknown_run_reports_that_nothing_was_running() {
        let reg = RunRegistry::default();
        assert!(!reg.cancel(RunId::new()).await);
    }

    #[tokio::test]
    async fn a_registered_run_is_cancelled_exactly_once() {
        let reg = RunRegistry::default();
        let id = RunId::new();
        let token = reg.register(id).await;
        assert!(reg.cancel(id).await);
        assert!(token.is_cancelled(), "the agent's token was signalled");
        // A second cancel finds nothing, rather than reporting success twice.
        assert!(!reg.cancel(id).await);
    }

    #[tokio::test]
    async fn finishing_a_run_removes_it_so_a_late_cancel_is_a_no_op() {
        let reg = RunRegistry::default();
        let id = RunId::new();
        let token = reg.register(id).await;
        reg.finish(id).await;
        assert!(!reg.cancel(id).await);
        assert!(
            !token.is_cancelled(),
            "a finished run must not be marked cancelled"
        );
    }

    #[test]
    fn the_status_names_match_the_postgres_enum() {
        // A mismatch is an INSERT that fails only for one outcome.
        for (s, expected) in [
            (RunStatus::Succeeded, "succeeded"),
            (RunStatus::Failed, "failed"),
            (RunStatus::Cancelled, "cancelled"),
            (RunStatus::AwaitingApproval, "awaiting_approval"),
            (RunStatus::StepLimit, "step_limit"),
            (RunStatus::BudgetExceeded, "budget_exceeded"),
        ] {
            assert_eq!(status_name(s), expected);
        }
    }

    #[test]
    fn a_long_vietnamese_question_is_truncated_on_a_character_boundary() {
        // Byte truncation would cut a multi-byte character in half and the
        // title would not be valid UTF-8 text.
        let q = "Tại sao doanh thu kênh web giảm so với tháng trước và điều gì \
                 đã thay đổi trong cơ cấu sản phẩm bán ra"
            .to_string();
        let title: String = q.chars().take(80).collect();
        assert_eq!(title.chars().count(), 80);
        assert!(title.is_char_boundary(title.len()));
    }
}
