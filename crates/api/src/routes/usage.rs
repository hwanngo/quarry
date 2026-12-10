//! `GET /api/usage` — what this workspace has spent.
//!
//! Self-hosting with a local model means the money number is often zero; the
//! token and latency numbers are what matter then, so all three are reported
//! rather than cost alone.

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::Identity;
use crate::error::ApiResult;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct UsageQuery {
    #[serde(default = "d_days")]
    pub days: i64,
}

fn d_days() -> i64 {
    30
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub days: i64,
    pub totals: Totals,
    pub by_day: Vec<DayUsage>,
    pub by_model: Vec<ModelUsage>,
    pub latency: Latency,
}

#[derive(Debug, Serialize, Default)]
pub struct Totals {
    pub runs: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cost_usd: f64,
    pub succeeded: i64,
    pub failed: i64,
    pub cache_hit_tokens: i64,
}

#[derive(Debug, Serialize)]
pub struct DayUsage {
    pub day: chrono::NaiveDate,
    pub runs: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cost_usd: f64,
}

#[derive(Debug, Serialize)]
pub struct ModelUsage {
    pub model: String,
    pub runs: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cost_usd: f64,
}

/// Percentiles, not an average: an average latency hides the slow tail that
/// users actually complain about.
#[derive(Debug, Serialize, Default)]
pub struct Latency {
    pub p50_ms: i64,
    pub p95_ms: i64,
    pub max_ms: i64,
}

pub async fn usage(
    State(state): State<AppState>,
    identity: Identity,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<UsageReport>> {
    let days = q.days.clamp(1, 365);
    let ws = identity.workspace_id.as_uuid();

    let totals_row = sqlx::query(
        "SELECT count(*) AS runs, \
                coalesce(sum(tokens_in),0) AS tokens_in, \
                coalesce(sum(tokens_out),0) AS tokens_out, \
                coalesce(sum(tokens_cached),0) AS cache_hit_tokens, \
                coalesce(sum(cost_usd),0) AS cost_usd, \
                count(*) FILTER (WHERE status = 'succeeded') AS succeeded, \
                count(*) FILTER (WHERE status = 'failed') AS failed \
           FROM agent_runs \
          WHERE workspace_id = $1 AND created_at > now() - ($2 || ' days')::interval",
    )
    .bind(ws)
    .bind(days.to_string())
    .fetch_one(&state.db)
    .await?;

    let latency_row = sqlx::query(
        "SELECT coalesce(percentile_disc(0.5) WITHIN GROUP (ORDER BY latency_ms), 0) AS p50, \
                coalesce(percentile_disc(0.95) WITHIN GROUP (ORDER BY latency_ms), 0) AS p95, \
                coalesce(max(latency_ms), 0) AS worst \
           FROM agent_runs \
          WHERE workspace_id = $1 AND latency_ms IS NOT NULL \
            AND created_at > now() - ($2 || ' days')::interval",
    )
    .bind(ws)
    .bind(days.to_string())
    .fetch_one(&state.db)
    .await?;

    let by_day = sqlx::query(
        "SELECT day, sum(runs) AS runs, sum(tokens_in) AS tokens_in, \
                sum(tokens_out) AS tokens_out, sum(cost_usd) AS cost_usd \
           FROM daily_usage \
          WHERE workspace_id = $1 AND day > current_date - $2::int \
          GROUP BY day ORDER BY day",
    )
    .bind(ws)
    .bind(days as i32)
    .fetch_all(&state.db)
    .await?;

    let by_model = sqlx::query(
        "SELECT model, sum(runs) AS runs, sum(tokens_in) AS tokens_in, \
                sum(tokens_out) AS tokens_out, sum(cost_usd) AS cost_usd \
           FROM daily_usage \
          WHERE workspace_id = $1 AND day > current_date - $2::int \
          GROUP BY model ORDER BY sum(cost_usd) DESC, sum(runs) DESC",
    )
    .bind(ws)
    .bind(days as i32)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(UsageReport {
        days,
        totals: Totals {
            runs: totals_row.try_get("runs").unwrap_or(0),
            tokens_in: totals_row.try_get("tokens_in").unwrap_or(0),
            tokens_out: totals_row.try_get("tokens_out").unwrap_or(0),
            cost_usd: totals_row.try_get("cost_usd").unwrap_or(0.0),
            succeeded: totals_row.try_get("succeeded").unwrap_or(0),
            failed: totals_row.try_get("failed").unwrap_or(0),
            cache_hit_tokens: totals_row.try_get("cache_hit_tokens").unwrap_or(0),
        },
        by_day: by_day
            .iter()
            .map(|r| DayUsage {
                day: r.try_get("day").unwrap_or_default(),
                runs: r.try_get("runs").unwrap_or(0),
                tokens_in: r.try_get("tokens_in").unwrap_or(0),
                tokens_out: r.try_get("tokens_out").unwrap_or(0),
                cost_usd: r.try_get("cost_usd").unwrap_or(0.0),
            })
            .collect(),
        by_model: by_model
            .iter()
            .map(|r| ModelUsage {
                model: r.try_get("model").unwrap_or_default(),
                runs: r.try_get("runs").unwrap_or(0),
                tokens_in: r.try_get("tokens_in").unwrap_or(0),
                tokens_out: r.try_get("tokens_out").unwrap_or(0),
                cost_usd: r.try_get("cost_usd").unwrap_or(0.0),
            })
            .collect(),
        latency: Latency {
            p50_ms: latency_row.try_get("p50").unwrap_or(0),
            p95_ms: latency_row.try_get("p95").unwrap_or(0),
            max_ms: latency_row.try_get("worst").unwrap_or(0),
        },
    }))
}
