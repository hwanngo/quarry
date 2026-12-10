//! Running a suite.
//!
//! The agent under test is the real one, over the real connectors, driven
//! through the same event stream the product uses. A separate "eval path"
//! would measure code nobody runs.
//!
//! Cases run concurrently with a bound: a local model serving one request at a
//! time gets no faster from fifty in flight, and the queue depth distorts the
//! latency numbers the report prints.

use std::sync::Arc;

use quarry_agent::event::AgentEvent;
use quarry_agent::tools::sql::SqlToolContext;
use quarry_agent::{Agent, AgentConfig, RunRequest, ToolRegistry};
use quarry_connectors::{FilesConfig, FilesConnector};
use quarry_core::{Config, Connector, QueryResult, RunId, SourceId, WorkspaceId};
use quarry_llm::Gateway;
use quarry_sandbox::{Allowlist, Dialect, SqlPolicy, validate};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::cases::{Case, Suite};
use crate::report::{Report, SuiteResult};
use crate::score::{Budget, CaseOutcome, RunEvidence, score_case};

#[derive(Debug, Clone)]
pub struct EvalConfig {
    /// Where `evals/datasets/<name>` lives.
    pub datasets_dir: std::path::PathBuf,
    /// How many cases run at once.
    pub concurrency: usize,
    /// Pin a model, to compare two of them over the same suite.
    pub model: Option<String>,
    pub budget: Budget,
    pub agent: AgentConfig,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            datasets_dir: std::path::PathBuf::from("evals/datasets"),
            // Four: enough to hide network latency, few enough that a local
            // model is not queueing behind itself and inflating every
            // latency number in the report.
            concurrency: 4,
            model: None,
            budget: Budget::default(),
            agent: AgentConfig::default(),
        }
    }
}

pub struct Runner {
    gateway: Arc<Gateway>,
    config: EvalConfig,
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Runner {
    pub fn new(gateway: Arc<Gateway>, config: EvalConfig) -> Self {
        Self { gateway, config }
    }

    pub fn from_config(config: Arc<Config>, eval: EvalConfig) -> quarry_core::Result<Self> {
        Ok(Self {
            gateway: Arc::new(Gateway::new(config)?),
            config: eval,
        })
    }

    /// Run every case in the suite.
    pub async fn run_suite(&self, suite: &Suite) -> quarry_core::Result<SuiteResult> {
        let started = std::time::Instant::now();
        let connector = self.open_dataset(&suite.dataset).await?;
        let tables = connector.list_tables().await?;

        let permits = Arc::new(Semaphore::new(self.config.concurrency.max(1)));
        let mut handles = Vec::new();

        for case in &suite.cases {
            let permits = permits.clone();
            let case = case.clone();
            let connector = connector.clone();
            let tables = tables.clone();
            let gateway = self.gateway.clone();
            let config = self.config.clone();

            handles.push(tokio::spawn(async move {
                let _permit = permits.acquire().await.expect("semaphore");
                run_case(&case, connector, tables, gateway, config).await
            }));
        }

        let mut outcomes = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(outcome) => outcomes.push(outcome),
                Err(e) => tracing::error!(error = %e, "a case task panicked"),
            }
        }
        // Spawned tasks finish out of order; a stable report needs a stable
        // order.
        outcomes.sort_by(|a, b| a.case_id.cmp(&b.case_id));

        Ok(SuiteResult::new(
            suite,
            outcomes,
            started.elapsed().as_millis() as u64,
            self.config.model.clone(),
        ))
    }

    /// Run several suites into one report.
    pub async fn run(&self, suites: &[Suite]) -> quarry_core::Result<Report> {
        let mut results = Vec::new();
        for suite in suites {
            results.push(self.run_suite(suite).await?);
        }
        Ok(Report::new(results))
    }

    async fn open_dataset(&self, dataset: &str) -> quarry_core::Result<Arc<dyn Connector>> {
        let root = self.config.datasets_dir.join(dataset);
        Ok(Arc::new(
            FilesConnector::open(
                SourceId::new(),
                &FilesConfig {
                    root,
                    files: vec![],
                },
            )
            .await?,
        ))
    }
}

async fn run_case(
    case: &Case,
    connector: Arc<dyn Connector>,
    tables: Vec<quarry_core::TableDescriptor>,
    gateway: Arc<Gateway>,
    config: EvalConfig,
) -> CaseOutcome {
    let policy = SqlPolicy::new(Dialect::from_name(connector.dialect()))
        .with_row_limit(config.agent.row_limit)
        .with_timeout_ms(config.agent.timeout_ms)
        .with_allowlist(Allowlist::from_tables(
            tables.iter().map(|t| t.qualified_name()),
        ));

    let sql_ctx = Arc::new(SqlToolContext::new(connector.clone(), policy.clone(), 50));
    let registry = ToolRegistry::new().with(quarry_agent::tools::read_tools(sql_ctx.clone()));

    let mut agent_config = config.agent.clone();
    agent_config.locale = case.locale.clone();
    let agent = Agent::new(gateway, registry, sql_ctx.clone(), agent_config);

    let request = RunRequest {
        run_id: RunId::new(),
        workspace_id: WorkspaceId::new(),
        source_id: connector.source_id(),
        question: case.question.clone(),
        locale: case.locale.clone(),
        history: vec![],
        // The whole schema: retrieval is measured by its own suite, and
        // mixing the two makes a retrieval miss look like a reasoning error.
        tables: tables.clone(),
        examples: vec![],
        retrieval_how: "whole_schema".into(),
        pinned_model: config.model.clone(),
    };

    let (tx, mut rx) = mpsc::channel(256);
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        events
    });
    let outcome = agent.run(request, tx, CancellationToken::new()).await;
    let events: Vec<AgentEvent> = collector.await.unwrap_or_default();

    // The reference query runs through the same guardrails as the agent's own
    // SQL — a reference the product could not execute is not a reference.
    let reference = match case.expect.reference_sql() {
        Some(sql) => reference_result(sql, &connector, &policy).await,
        None => None,
    };

    let evidence = RunEvidence {
        outcome,
        events,
        last_result: sql_ctx.last_result().await,
        reference,
    };
    score_case(case, &evidence, config.budget)
}

async fn reference_result(
    sql: &str,
    connector: &Arc<dyn Connector>,
    policy: &SqlPolicy,
) -> Option<QueryResult> {
    match validate(sql, policy) {
        Ok(validated) => match connector
            .run_query(&validated.sql, validated.row_limit, validated.timeout_ms)
            .await
        {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::error!(error = %e, sql, "a case's reference query failed");
                None
            }
        },
        Err(e) => {
            tracing::error!(error = %e, sql, "a case's reference query is not valid SQL");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_concurrency_does_not_queue_a_local_model_behind_itself() {
        // A local model serving one request at a time gets no faster from
        // fifty in flight, and the queue depth would distort every latency
        // number in the report.
        let c = EvalConfig::default();
        assert!(
            c.concurrency >= 1 && c.concurrency <= 8,
            "{}",
            c.concurrency
        );
    }

    #[test]
    fn the_runner_pins_no_model_unless_asked() {
        // The default is to measure the configured routing, which is what a
        // user would get.
        assert!(EvalConfig::default().model.is_none());
    }
}
