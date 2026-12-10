//! The loop.
//!
//! ```text
//!   retrieve ─→ route ─→ ┌─────────────────────────────┐
//!                        │ model                       │
//!                        │  ├─ text        → finish    │
//!                        │  └─ tool call   → validate  │
//!                        │                   ├─ ok   → run → observe ─┐
//!                        │                   └─ bad  → observe ───────┤
//!                        └───────────────────────────────◀────────────┘
//! ```
//!
//! Every exit is bounded. The loop stops on an answer, on `max_steps`, on the
//! token budget, on the wall clock, on cancellation, or on an action that
//! needs a human — never on "the model stopped asking for tools", which is a
//! property of the model rather than of this code.

use std::sync::Arc;
use std::time::{Duration, Instant};

use quarry_core::llm::{ChatRequest, FinishReason, ToolChoice, Usage};
use quarry_core::message::ToolResult;
use quarry_core::{
    Config, ErrorCode, Message, QuarryError, Result, RunId, SourceId, TableDescriptor, ToolContext,
    WorkspaceId, err,
};
use quarry_llm::{Gateway, Router};
use quarry_retrieval::VerifiedExample;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::event::{AgentEvent, RunOutcome, RunStatus};
use crate::prompt;
use crate::registry::ToolRegistry;
use crate::tools::sql::SqlToolContext;

/// Bounds for one run. Defaults come from `config.yaml`.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub max_steps: u32,
    pub max_tokens_per_run: u64,
    pub wall_clock: Duration,
    /// How many times the same error code may come back before the run stops.
    /// Two repairs, then stop: a model that cannot fix an error in two tries
    /// will not fix it in ten, and each try costs a full round trip.
    pub max_consecutive_failures: u32,
    pub row_limit: usize,
    pub timeout_ms: u64,
    pub locale: String,
    /// The operator's own guardrails. Empty by default: a deployment that
    /// configures none pays nothing for the feature.
    pub hooks: Vec<quarry_core::HookConfig>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 12,
            max_tokens_per_run: 100_000,
            wall_clock: Duration::from_secs(180),
            max_consecutive_failures: 3,
            row_limit: 1000,
            timeout_ms: 15_000,
            locale: "en-US".into(),
            hooks: Vec::new(),
        }
    }
}

impl AgentConfig {
    pub fn from_config(config: &Config) -> Self {
        Self {
            max_steps: config.limits.max_steps,
            max_tokens_per_run: config.limits.token_budget,
            wall_clock: Duration::from_secs(config.limits.wall_clock_s),
            max_consecutive_failures: config.limits.max_repairs_per_error,
            row_limit: config.limits.sql_row_limit,
            timeout_ms: config.limits.sql_timeout_ms,
            locale: "en-US".into(),
            hooks: config.guardrails.hooks.clone(),
        }
    }
}

/// One question to answer.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub run_id: RunId,
    pub workspace_id: WorkspaceId,
    pub source_id: SourceId,
    pub question: String,
    pub locale: String,
    /// Turns from this conversation, oldest first, already trimmed to fit.
    pub history: Vec<Message>,
    /// Candidate tables, from retrieval. Passing them in rather than doing
    /// retrieval here keeps the loop testable without a database.
    pub tables: Vec<TableDescriptor>,
    pub examples: Vec<VerifiedExample>,
    /// How retrieval chose, for the trace.
    pub retrieval_how: String,
    /// Pin the model instead of letting the router decide.
    pub pinned_model: Option<String>,
}

/// What a run has spent so far, readable from outside `run_inner`.
///
/// This exists because the two ways a run can fail lose different things. An
/// error returned from `run_inner` could in principle carry its own totals
/// out with it; a wall-clock timeout drops that future entirely, locals and
/// all, so there is nothing left to carry. Shared state is the only thing
/// both paths can report from.
///
/// It matters because the alternative is what this code used to do: report a
/// failed run as zero steps, zero tokens and zero cost. Those runs had spent
/// 60 to 145 seconds and executed SQL. The usage dashboard then repeats the
/// zero, and every total built on it understates real spend — the same shape
/// as the `unwrap_or(0.0)` that once made every cost in the product read
/// $0.00.
#[derive(Debug, Default, Clone)]
struct Spent {
    steps: u32,
    usage: Usage,
    cost_usd: f64,
    model: String,
}

#[allow(missing_debug_implementations)]
pub struct Agent {
    gateway: Arc<Gateway>,
    router: Router,
    registry: ToolRegistry,
    sql_ctx: Arc<SqlToolContext>,
    config: AgentConfig,
}

impl Agent {
    pub fn new(
        gateway: Arc<Gateway>,
        registry: ToolRegistry,
        sql_ctx: Arc<SqlToolContext>,
        config: AgentConfig,
    ) -> Self {
        let router = Router::new(gateway.config().routing.clone());
        Self {
            gateway,
            router,
            registry,
            sql_ctx,
            config,
        }
    }

    /// Run to completion, sending events as they happen.
    ///
    /// Returns the outcome as well as sending it, so a caller that only wants
    /// the answer need not drain the channel.
    pub async fn run(
        &self,
        req: RunRequest,
        events: mpsc::Sender<AgentEvent>,
        cancel: CancellationToken,
    ) -> RunOutcome {
        let started = Instant::now();

        // The wall clock bounds the WHOLE run, not just the gaps between
        // steps. The per-iteration check below cannot stop a step that never
        // ends, and a provider that accepts a connection and then goes quiet
        // is exactly that: found in a real run against a local model that had
        // wedged, where the agent sat at "chose a model" indefinitely while a
        // 180s bound was configured and never fired.
        //
        // The HTTP client's own timeout is deliberately long, because a cold
        // model legitimately takes minutes to load its weights. That is the
        // provider's budget, not the run's.
        let spent = Arc::new(Mutex::new(Spent::default()));
        let bounded = tokio::time::timeout(
            self.config.wall_clock,
            self.run_inner(&req, &events, &cancel, started, &spent),
        );

        let result = match bounded.await {
            Ok(result) => result,
            Err(_) => Err(err!(
                WallClockExceeded,
                limit_s = self.config.wall_clock.as_secs().to_string(),
                elapsed_ms = started.elapsed().as_millis().to_string()
            )),
        };

        match result {
            Ok(outcome) => {
                let _ = events.send(AgentEvent::Finished(outcome.clone())).await;
                outcome
            }
            Err(e) => {
                // What it spent before it failed, not zero. See `Spent`.
                let spent = spent.lock().await.clone();
                let outcome = RunOutcome {
                    run_id: req.run_id,
                    status: if e.code == ErrorCode::RunCancelled {
                        RunStatus::Cancelled
                    } else {
                        RunStatus::Failed
                    },
                    answer: String::new(),
                    sql_executed: self.sql_ctx.executed_sql().await,
                    steps: spent.steps,
                    usage: spent.usage,
                    cost_usd: spent.cost_usd,
                    latency_ms: started.elapsed().as_millis() as u64,
                    model: spent.model,
                    error_code: Some(e.code),
                    error_params: e.params.clone(),
                    error_detail: e.detail.clone(),
                };
                let _ = events.send(AgentEvent::Finished(outcome.clone())).await;
                outcome
            }
        }
    }

    async fn run_inner(
        &self,
        req: &RunRequest,
        events: &mpsc::Sender<AgentEvent>,
        cancel: &CancellationToken,
        started: Instant,
        spent: &Arc<Mutex<Spent>>,
    ) -> Result<RunOutcome> {
        let _ = events
            .send(AgentEvent::Started {
                run_id: req.run_id,
                question: req.question.clone(),
                locale: req.locale.clone(),
            })
            .await;

        // Before the model, before retrieval is used, before a token is
        // spent: a question the deployment will not answer should cost it
        // nothing.
        self.hooks(req, quarry_core::HookStage::Question, None, None)
            .await?;

        let _ = events
            .send(AgentEvent::Retrieved {
                tables: req.tables.iter().map(|t| t.qualified_name()).collect(),
                examples: req.examples.len(),
                how: req.retrieval_how.clone(),
            })
            .await;

        // Routing: cheap model unless the question looks hard.
        let decision = match &req.pinned_model {
            Some(name) => Router::pinned(name),
            None => self.router.route(&req.question, req.tables.len()),
        };
        let mut model = decision.model.clone();
        let _ = events
            .send(AgentEvent::Routed {
                model: model.clone(),
                reason: decision.reason.as_str().to_string(),
            })
            .await;

        let dialect = self.sql_ctx.connector.dialect();
        let system = prompt::system_prompt(dialect, &req.locale, self.registry.has_write_tools());

        let mut messages = req.history.clone();
        messages.push(Message::user(prompt::user_turn(
            &req.question,
            &prompt::schema_block(&req.tables),
            &prompt::examples_block(&req.examples),
        )));

        let tool_ctx = ToolContext {
            workspace_id: req.workspace_id,
            run_id: req.run_id,
            locale: req.locale.clone(),
            row_limit: self.config.row_limit,
            timeout_ms: self.config.timeout_ms,
        };

        let mut usage = Usage::default();
        let mut cost = 0.0;
        let mut answer = String::new();
        let mut step = 0u32;
        let mut seq = 0u32;
        // Tracks the same failure repeating, which is the shape of a model
        // that cannot recover rather than one that is making progress.
        let mut last_failure: Option<ErrorCode> = None;
        let mut repeats = 0u32;

        loop {
            if cancel.is_cancelled() {
                return Err(QuarryError::new(ErrorCode::RunCancelled));
            }
            if step >= self.config.max_steps {
                return Ok(self
                    .finish(
                        req,
                        RunStatus::StepLimit,
                        answer,
                        step,
                        usage,
                        cost,
                        started,
                        model,
                        Some(err!(StepLimitReached, steps = step.to_string())),
                    )
                    .await);
            }
            if usage.total() > self.config.max_tokens_per_run {
                return Ok(self
                    .finish(
                        req,
                        RunStatus::BudgetExceeded,
                        answer,
                        step,
                        usage,
                        cost,
                        started,
                        model,
                        Some(err!(
                            TokenBudgetExceeded,
                            used = usage.total().to_string(),
                            budget = self.config.max_tokens_per_run.to_string()
                        )),
                    )
                    .await);
            }
            if started.elapsed() > self.config.wall_clock {
                return Ok(self
                    .finish(
                        req,
                        RunStatus::BudgetExceeded,
                        answer,
                        step,
                        usage,
                        cost,
                        started,
                        model,
                        Some(err!(
                            WallClockExceeded,
                            elapsed_ms = started.elapsed().as_millis().to_string()
                        )),
                    )
                    .await);
            }

            step += 1;

            let request = ChatRequest {
                model: model.clone(),
                system: Some(system.clone()),
                messages: messages.clone(),
                tools: self.registry.declarations(),
                tool_choice: if self.registry.is_empty() {
                    ToolChoice::None
                } else {
                    ToolChoice::Auto
                },
                max_tokens: Some(2048),
                temperature: Some(0.0),
            };

            // One model call. Cancellation wins over waiting for it.
            let response = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(QuarryError::new(ErrorCode::RunCancelled));
                }
                r = self.gateway.complete_with_cost(request) => r,
            };

            let (response, call_cost) = match response {
                Ok(pair) => pair,
                // A model that is down on the cheap tier is worth one try on
                // the strong one; a model that is out of context is not.
                Err(e) if e.code == ErrorCode::ContextWindowExceeded => {
                    match self.router.escalate(&model) {
                        Some(next) => {
                            model = next.model.clone();
                            let _ = events
                                .send(AgentEvent::Routed {
                                    model: model.clone(),
                                    reason: "escalated: the context window was exceeded".into(),
                                })
                                .await;
                            continue;
                        }
                        None => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            };

            usage = usage + response.usage;
            cost += call_cost.cost_usd;
            // Record it where a failure can still read it. Done here rather
            // than at each exit, because the exit that loses the most — the
            // wall clock — never runs any code in this function again.
            {
                let mut s = spent.lock().await;
                s.steps = step;
                s.usage = usage;
                s.cost_usd = cost;
                s.model = model.clone();
            }

            let text = response.text.clone();
            if !text.is_empty() {
                let _ = events.send(AgentEvent::Delta { text: text.clone() }).await;
            }

            let calls = response.tool_calls.clone();
            if calls.is_empty() || response.finish_reason != FinishReason::ToolUse {
                // A model that stopped with no text and no tool call, on the
                // first step, produced nothing. Reporting that as a success
                // with an empty answer hides the cause and hands the UI a
                // blank card.
                //
                // Seen twelve times in one evaluation run against a
                // reasoning model: its prose goes in `reasoning_content`, and
                // the whole output budget was spent there before any reached
                // `content`. `Length` says exactly that, and raising
                // `max_output_tokens` is the fix — which a caller can only
                // act on if they are told.
                if text.is_empty() && answer.is_empty() {
                    return Err(err!(
                        ModelSaidNothing,
                        model = model.clone(),
                        finish_reason = format!("{:?}", response.finish_reason),
                        tokens_out = response.usage.tokens_out.to_string()
                    ));
                }
                // The model answered.
                answer = if text.is_empty() { answer } else { text };
                // The last gate. A hook that refuses here fails the run
                // rather than returning a redacted answer: a rewrite from
                // a config file, invisible to the person reading it, is
                // not something this should be able to do.
                self.hooks(req, quarry_core::HookStage::Answer, None, Some(&answer))
                    .await?;
                return Ok(self
                    .finish(
                        req,
                        RunStatus::Succeeded,
                        answer,
                        step,
                        usage,
                        cost,
                        started,
                        model,
                        None,
                    )
                    .await);
            }

            // Record the assistant turn before the results, so the next
            // request is a valid conversation for both protocols.
            messages.push(Message::assistant_calls(
                (!text.is_empty()).then(|| text.clone()),
                calls.clone(),
            ));

            for call in calls {
                seq += 1;
                let _ = events
                    .send(AgentEvent::ToolStarted {
                        seq,
                        tool: call.name.clone(),
                        input: call.arguments.clone(),
                    })
                    .await;

                // A tool that needs a human stops the loop here. Deciding
                // before the call, not after, is what makes "calling it never
                // performs it" true.
                if let Some(tool) = self.registry.get(&call.name)
                    && tool.requires_approval()
                {
                    let out = self
                        .registry
                        .call(&call.name, call.arguments.clone(), &tool_ctx)
                        .await?;
                    let action: crate::tools::write::ProposedAction =
                        serde_json::from_value(out.meta.unwrap_or_default())
                            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;
                    let action_id = quarry_core::ActionId::new();
                    let _ = events
                        .send(AgentEvent::ApprovalRequired {
                            action_id,
                            tool: action.tool.clone(),
                            summary: action.summary.clone(),
                            payload: action.payload.clone(),
                        })
                        .await;
                    return Ok(self
                        .finish(
                            req,
                            RunStatus::AwaitingApproval,
                            if text.is_empty() {
                                action.summary
                            } else {
                                text
                            },
                            step,
                            usage,
                            cost,
                            started,
                            model,
                            None,
                        )
                        .await);
                }

                let tool_started = Instant::now();
                // The SQL stage of the operator's guardrails, on any tool
                // call carrying a statement.
                //
                // A refusal here takes the same road as a refusal from the
                // AST guardrails: the model is told, and may write a
                // different query. An operator's rule is usually about one
                // column or one join, and failing the whole run when the
                // next query would have been fine serves nobody. The
                // repair counter bounds it either way.
                //
                // Worth knowing: this sees the statement the model wrote,
                // before Quarry rewrites it — so a `LIMIT` Quarry adds is
                // not yet on it. The AST checks still run afterwards, so a
                // hook can refuse but can never be the thing that lets
                // something through.
                let hook_verdict = match call.arguments.get("sql").and_then(|s| s.as_str()) {
                    Some(sql) => {
                        self.hooks(req, quarry_core::HookStage::Sql, Some(sql), None)
                            .await
                    }
                    None => Ok(()),
                };

                match match hook_verdict {
                    Err(e) => Err(e),
                    Ok(()) => {
                        self.registry
                            .call(&call.name, call.arguments.clone(), &tool_ctx)
                            .await
                    }
                } {
                    Ok(out) => {
                        last_failure = None;
                        repeats = 0;
                        let duration_ms = tool_started.elapsed().as_millis() as u64;
                        let summary = out
                            .result
                            .as_ref()
                            .map(|r| format!("{} rows", r.row_count()))
                            .unwrap_or_else(|| "ok".into());
                        let _ = events
                            .send(AgentEvent::ToolFinished {
                                seq,
                                tool: call.name.clone(),
                                summary,
                                result: out.result.clone(),
                                chart: out.chart.clone(),
                                duration_ms,
                            })
                            .await;
                        messages.push(Message::tool_results(vec![ToolResult {
                            tool_call_id: call.id.clone(),
                            content: out.content.clone(),
                            is_error: false,
                        }]));
                    }
                    Err(e) => {
                        // The same code again means the model is stuck.
                        if last_failure == Some(e.code) {
                            repeats += 1;
                        } else {
                            last_failure = Some(e.code);
                            repeats = 1;
                        }

                        let _ = events
                            .send(AgentEvent::ToolFailed {
                                seq,
                                tool: call.name.clone(),
                                code: e.code,
                                params: e.params.clone(),
                                detail: e.detail.clone(),
                            })
                            .await;

                        if repeats >= self.config.max_consecutive_failures {
                            return Ok(self
                                .finish(
                                    req,
                                    RunStatus::Failed,
                                    answer,
                                    step,
                                    usage,
                                    cost,
                                    started,
                                    model,
                                    Some(e),
                                )
                                .await);
                        }

                        // Hand the error back so the model can repair it. The
                        // code and the driver's message are both useful; the
                        // fence keeps them data.
                        messages.push(Message::tool_results(vec![ToolResult {
                            tool_call_id: call.id.clone(),
                            content: prompt::wrap_tool_output(&call.name, &e.for_model()),
                            is_error: true,
                        }]));
                    }
                }
            }
        }
    }

    /// Ask the operator's guardrails about this stage.
    ///
    /// Returns immediately with none configured, so the call sites need no
    /// `if` around them.
    async fn hooks(
        &self,
        req: &RunRequest,
        stage: quarry_core::HookStage,
        sql: Option<&str>,
        answer: Option<&str>,
    ) -> Result<()> {
        if self.config.hooks.is_empty() {
            return Ok(());
        }
        let input = quarry_sandbox::hook::HookInput {
            stage: stage.as_str(),
            question: &req.question,
            sql,
            answer,
            workspace_id: req.workspace_id.to_string(),
            locale: &req.locale,
        };
        quarry_sandbox::hook::check(&self.config.hooks, stage, &input).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        req: &RunRequest,
        status: RunStatus,
        answer: String,
        steps: u32,
        usage: Usage,
        cost_usd: f64,
        started: Instant,
        model: String,
        error: Option<QuarryError>,
    ) -> RunOutcome {
        RunOutcome {
            run_id: req.run_id,
            status,
            answer,
            sql_executed: self.sql_ctx.executed_sql().await,
            steps,
            usage,
            cost_usd,
            latency_ms: started.elapsed().as_millis() as u64,
            model,
            error_code: error.as_ref().map(|e| e.code),
            error_params: error.as_ref().map(|e| e.params.clone()).unwrap_or_default(),
            error_detail: error.and_then(|e| e.detail),
        }
    }
}
