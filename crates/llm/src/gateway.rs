//! The gateway: one object in front of every configured model.
//!
//! Responsibilities, in the order a call meets them:
//! 1. resolve the logical model name to a `ModelConfig`
//! 2. refuse off-host calls when `offline_only` is set
//! 3. mask PII when the workspace asked for it
//! 4. serve from cache when the request is deterministic
//! 5. build the protocol-specific body, inject the key, call with retry
//! 6. normalise the answer, count tokens and cost, record the trace
//!
//! The `tool_support` fallback also lives here: a model without native tool
//! calling gets the tool list in its system prompt and its reply parsed back
//! into a `ToolCall`, so nothing above the gateway needs to care.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use futures::stream::BoxStream;
use quarry_core::config::{Config, Protocol, ToolSupport, is_local_url};
use quarry_core::llm::{ChatRequest, ChatResponse, FinishReason, StreamEvent, ToolChoice, Usage};
use quarry_core::{
    ErrorCode, LlmProvider, Message, ModelConfig, QuarryError, Result, Role, ToolCall,
};

use crate::cache::{CacheKey, ResponseCache};
use crate::protocol::{self, StreamDecoder};
use crate::retry::{RetryPolicy, classify_status, with_retry};
use crate::router::Router;
use crate::tool_json::{self, JsonDecision};

/// What one call cost. Recorded on `agent_steps` and summed onto `agent_runs`.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct CallCost {
    pub usage: Usage,
    pub cost_usd: f64,
    pub latency_ms: u64,
    pub from_cache: bool,
}

#[derive(Debug)]
pub struct Gateway {
    config: Arc<Config>,
    http: reqwest::Client,
    cache: ResponseCache,
    retry: RetryPolicy,
    router: Router,
}

impl Gateway {
    pub fn new(config: Arc<Config>) -> Result<Self> {
        let http = reqwest::Client::builder()
            // Pooling matters: the eval runner opens dozens of concurrent
            // questions against one local server.
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))?;

        let cache = ResponseCache::new(
            config.cache.enabled,
            Duration::from_secs(config.cache.ttl_s),
            2_048,
        );
        let router = Router::new(config.routing.clone());
        Ok(Self {
            config,
            http,
            cache,
            retry: RetryPolicy::default(),
            router,
        })
    }

    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    pub fn router(&self) -> &Router {
        &self.router
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Resolve a logical name and enforce the offline promise.
    fn resolve(&self, name: &str) -> Result<&ModelConfig> {
        let cfg = self.config.model(name)?;
        if self.config.guardrails.offline_only {
            // A command has no URL, and `is_local_url("")` answers "local"
            // for an empty one — which would have let any CLI model through
            // this check, `claude -p` and its remote API included. Being on
            // this host is not the same as keeping the data on it, so the
            // command has to declare it.
            let on_host = match cfg.protocol {
                Protocol::Cli => cfg.cli.as_ref().is_some_and(|c| c.local),
                _ => is_local_url(&cfg.base_url),
            };
            if !on_host {
                return Err(QuarryError::new(ErrorCode::Forbidden)
                    .param("model", name)
                    .detail("offline_only is set; this model is off-host"));
            }
        }
        if cfg.api_key_env.is_some() && cfg.api_key().is_none() {
            return Err(QuarryError::new(ErrorCode::MissingApiKey)
                .param("model", name)
                .param("env", cfg.api_key_env.clone().unwrap_or_default()));
        }
        Ok(cfg)
    }

    /// Prepare the request: mask PII if asked, and convert tools to a prompt
    /// for models that cannot call them natively.
    /// Returns the prepared request and, when the JSON fallback is in play,
    /// the original tool declarations — the prepared request no longer carries
    /// them, but the reply parser needs them to check the tool name.
    fn prepare(
        &self,
        cfg: &ModelConfig,
        mut req: ChatRequest,
    ) -> Result<(ChatRequest, Option<Vec<quarry_core::ToolDecl>>)> {
        if self.config.guardrails.mask_pii {
            if let Some(s) = req.system.as_mut() {
                *s = quarry_core::mask::mask_pii(s);
            }
            for m in &mut req.messages {
                // Only user-authored and tool-returned text can carry PII;
                // rewriting assistant tool-call arguments would corrupt SQL.
                if matches!(m.role, Role::User | Role::Tool) {
                    for b in &mut m.content {
                        match b {
                            quarry_core::ContentBlock::Text { text } => {
                                *text = quarry_core::mask::mask_pii(text);
                            }
                            quarry_core::ContentBlock::ToolResult(r) => {
                                r.content = quarry_core::mask::mask_pii(&r.content);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        let needs_json_fallback = !req.tools.is_empty()
            && matches!(
                cfg.tool_support,
                ToolSupport::JsonPrompt | ToolSupport::None
            );

        let mut original_tools = None;
        if needs_json_fallback {
            if cfg.tool_support == ToolSupport::None {
                return Err(QuarryError::new(ErrorCode::ProviderUnavailable)
                    .param("model", &cfg.name)
                    .detail("model is configured as tool_support: none but tools were requested"));
            }
            let described = tool_json::describe_tools(&req.tools);
            req.system = Some(match req.system.take() {
                Some(s) => format!("{s}\n\n{described}"),
                None => described,
            });
            original_tools = Some(std::mem::take(&mut req.tools));
            req.tool_choice = ToolChoice::None;
        }

        if req.estimated_tokens() > cfg.context_window as u64 {
            return Err(QuarryError::new(ErrorCode::ContextWindowExceeded)
                .param("model", &cfg.name)
                .param("estimated", req.estimated_tokens())
                .param("window", cfg.context_window));
        }
        Ok((req, original_tools))
    }

    /// Non-streaming call with cache, retry and cost accounting.
    pub async fn complete_with_cost(&self, req: ChatRequest) -> Result<(ChatResponse, CallCost)> {
        let started = Instant::now();
        let logical = req.model.clone();
        let cfg = self.resolve(&logical)?.clone();
        let (req, fallback_tools) = self.prepare(&cfg, req)?;

        let cache_key = CacheKey::of(&req, &cfg.model);
        if ResponseCache::is_cacheable(&req)
            && let Some(hit) = self.cache.get(&cache_key)
        {
            tracing::debug!(model = %logical, "cache hit");
            // A cache hit spent nothing: zero usage and zero cost, so the
            // dashboard shows the saving instead of phantom spend.
            return Ok((
                hit,
                CallCost {
                    usage: Usage::default(),
                    cost_usd: 0.0,
                    latency_ms: started.elapsed().as_millis() as u64,
                    from_cache: true,
                },
            ));
        }

        // A command-backed model branches before any of the HTTP machinery:
        // there is no body, no URL and no retry policy that makes sense for
        // a process spawn. Its own errors are already classified.
        if cfg.protocol == Protocol::Cli {
            let cli = cfg.cli.as_ref().ok_or_else(|| {
                QuarryError::new(ErrorCode::ConfigInvalid)
                    .param("model", &logical)
                    .detail("protocol is `cli` but no `cli` block was given")
            })?;
            let reply = protocol::cli::call(&cfg, cli, &req).await?;
            let mut parsed = reply.response;
            if let Some(tools) = &fallback_tools {
                parsed = Self::apply_json_fallback(parsed, tools)?;
            }
            let cost = CallCost {
                usage: parsed.usage,
                // A CLI that reports what it actually spent is believed over
                // our own per-token table: it knows its cache discounts and
                // its own model's prices, and we are guessing at both.
                cost_usd: reply.reported_cost_usd.unwrap_or_else(|| {
                    cfg.cost_usd(parsed.usage.tokens_in, parsed.usage.tokens_out)
                }),
                latency_ms: started.elapsed().as_millis() as u64,
                from_cache: false,
            };
            if ResponseCache::is_cacheable(&req) {
                self.cache.put(cache_key, parsed.clone());
            }
            let fields = protocol::cli::log_fields(cli);
            tracing::info!(
                model = %logical,
                command = %fields["command"],
                sandbox = %fields["sandbox"],
                tokens_in = parsed.usage.tokens_in,
                tokens_out = parsed.usage.tokens_out,
                cost_usd = cost.cost_usd,
                reported_cost = reply.reported_cost_usd.is_some(),
                latency_ms = cost.latency_ms,
                finish = ?parsed.finish_reason,
                "model call"
            );
            return Ok((parsed, cost));
        }

        let body = protocol::build_body(&cfg, &req, false)?;
        let url = cfg.chat_url();
        let headers = protocol::auth_headers(&cfg);

        let response = with_retry(self.retry, &format!("chat {logical}"), |_attempt| {
            let http = self.http.clone();
            let url = url.clone();
            let body = body.clone();
            let headers = headers.clone();
            let timeout = Duration::from_secs(cfg.timeout_s);
            async move {
                let mut rb = http.post(&url).json(&body).timeout(timeout);
                for (k, v) in &headers {
                    rb = rb.header(*k, v);
                }
                let resp = rb.send().await.map_err(|e| {
                    // A connection refused or a timeout is transient: the
                    // local model server may still be loading weights.
                    QuarryError::new(ErrorCode::ProviderUnavailable).detail(e)
                })?;
                let status = resp.status().as_u16();
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok());
                let text = resp.text().await.unwrap_or_default();
                if !(200..300).contains(&status) {
                    return Err(classify_status(status, retry_after, &text));
                }
                let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    QuarryError::new(ErrorCode::ProviderBadResponse)
                        .detail(format!("{e}; body was {:.300}", text))
                })?;
                Ok(json)
            }
        })
        .await?;

        let mut parsed = protocol::parse_response(&cfg, &response)?;

        if let Some(tools) = &fallback_tools {
            parsed = Self::apply_json_fallback(parsed, tools)?;
        }

        let cost = CallCost {
            usage: parsed.usage,
            cost_usd: cfg.cost_usd(parsed.usage.tokens_in, parsed.usage.tokens_out),
            latency_ms: started.elapsed().as_millis() as u64,
            from_cache: false,
        };

        if ResponseCache::is_cacheable(&req) {
            self.cache.put(cache_key, parsed.clone());
        }

        tracing::info!(
            model = %logical,
            vendor_model = %cfg.model,
            tokens_in = parsed.usage.tokens_in,
            tokens_out = parsed.usage.tokens_out,
            cost_usd = cost.cost_usd,
            latency_ms = cost.latency_ms,
            finish = ?parsed.finish_reason,
            "model call"
        );
        Ok((parsed, cost))
    }

    /// Re-interpret a prose reply as a tool call, for the JSON-prompt path.
    /// `tools` is the caller's original declaration list, kept by `prepare`
    /// so an invented tool name is still caught here.
    fn apply_json_fallback(
        mut parsed: ChatResponse,
        tools: &[quarry_core::ToolDecl],
    ) -> Result<ChatResponse> {
        let decision = tool_json::parse_decision(&parsed.text, tools, "json_fallback_0");
        match decision {
            Ok(JsonDecision::Call(c)) => {
                parsed.tool_calls = vec![c];
                parsed.text = String::new();
                parsed.finish_reason = FinishReason::ToolUse;
            }
            Ok(JsonDecision::Answer(a)) => {
                parsed.text = a;
                parsed.finish_reason = FinishReason::Stop;
            }
            Err(e) if e.code == ErrorCode::ToolNotFound => return Err(e),
            Err(_) => {
                // No JSON at all: treat the reply as a plain answer. Models on
                // this path do sometimes just answer, and failing the run for
                // a correct answer in the wrong envelope would be wrong.
                parsed.finish_reason = FinishReason::Stop;
            }
        }
        Ok(parsed)
    }

    /// Streaming call. The returned stream always ends with exactly one
    /// `StreamEvent::Done`, even if the provider closes the body abruptly.
    pub async fn stream_events(
        &self,
        req: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent>>> {
        let logical = req.model.clone();
        let cfg = self.resolve(&logical)?.clone();

        // Decide the fallback before preparing, so the tool description is
        // never added to the system prompt twice.
        let needs_json_fallback = !req.tools.is_empty()
            && matches!(
                cfg.tool_support,
                ToolSupport::JsonPrompt | ToolSupport::None
            );

        if needs_json_fallback {
            // The fallback needs the whole reply before it can decide, so
            // there is nothing to stream incrementally. Emit the final result
            // as a one-shot stream rather than pretending to stream tokens.
            let (resp, _) = self.complete_with_cost(req).await?;
            let mut events: Vec<Result<StreamEvent>> = resp
                .tool_calls
                .into_iter()
                .map(|c| Ok(StreamEvent::ToolCall(c)))
                .collect();
            if !resp.text.is_empty() {
                events.push(Ok(StreamEvent::Delta { text: resp.text }));
            }
            events.push(Ok(StreamEvent::Done {
                finish_reason: resp.finish_reason,
                usage: resp.usage,
            }));
            return Ok(futures::stream::iter(events).boxed());
        }

        let (req, _) = self.prepare(&cfg, req)?;
        let body = protocol::build_body(&cfg, &req, true)?;
        let mut rb = self
            .http
            .post(cfg.chat_url())
            .json(&body)
            // No overall timeout on a stream: a long answer is not a hang.
            // The agent's wall-clock budget is what bounds it.
            .timeout(Duration::from_secs(cfg.timeout_s.max(600)));
        for (k, v) in protocol::auth_headers(&cfg) {
            rb = rb.header(k, v);
        }

        let resp = rb
            .send()
            .await
            .map_err(|e| QuarryError::new(ErrorCode::ProviderUnavailable).detail(e))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok());
            let text = resp.text().await.unwrap_or_default();
            return Err(classify_status(status, retry_after, &text));
        }

        let protocol_kind = cfg.protocol;
        let stream = async_stream::try_stream! {
            let mut decoder = StreamDecoder::new(protocol_kind);
            let mut sse = resp.bytes_stream().eventsource();
            while let Some(frame) = sse.next().await {
                let frame = frame.map_err(|e| {
                    QuarryError::new(ErrorCode::ProviderBadResponse)
                        .detail(format!("SSE transport error: {e}"))
                })?;
                let name = if frame.event.is_empty() { None } else { Some(frame.event.as_str()) };
                for ev in decoder.push(name, &frame.data)? {
                    let is_done = matches!(ev, StreamEvent::Done { .. });
                    yield ev;
                    if is_done {
                        return;
                    }
                }
            }
            // Body ended without a terminal frame: close the stream properly
            // so the UI's spinner stops and the run is recorded.
            for ev in decoder.finish() {
                yield ev;
            }
        };
        Ok(stream.boxed())
    }

    /// Collect a stream into one response. Used by the eval runner, which
    /// wants the same code path the UI uses but a single value at the end.
    pub async fn collect_stream(&self, req: ChatRequest) -> Result<ChatResponse> {
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut finish = FinishReason::Stop;
        let mut usage = Usage::default();

        let mut stream = self.stream_events(req).await?;
        while let Some(ev) = stream.next().await {
            match ev? {
                StreamEvent::Delta { text: t } => text.push_str(&t),
                StreamEvent::ThinkingDelta { .. } => {}
                StreamEvent::ToolCall(c) => calls.push(c),
                StreamEvent::Done {
                    finish_reason,
                    usage: u,
                } => {
                    finish = finish_reason;
                    usage = u;
                }
            }
        }
        Ok(ChatResponse {
            text,
            tool_calls: calls,
            finish_reason: finish,
            usage,
            model_id: None,
            from_cache: false,
        })
    }

    pub fn cost_of(&self, model: &str, usage: Usage) -> f64 {
        self.config
            .model(model)
            .map(|c| c.cost_usd(usage.tokens_in, usage.tokens_out))
            .unwrap_or(0.0)
    }

    /// Embeddings for retrieval, via the OpenAI-compatible `/embeddings` route.
    pub async fn embed_with(&self, model: &str, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let cfg = self.resolve(model)?.clone();
        let mut rb = self
            .http
            .post(cfg.embeddings_url())
            .json(&serde_json::json!({ "model": cfg.model, "input": texts }))
            .timeout(Duration::from_secs(cfg.timeout_s));
        for (k, v) in protocol::auth_headers(&cfg) {
            rb = rb.header(k, v);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| QuarryError::new(ErrorCode::ProviderUnavailable).detail(e))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(classify_status(status, None, &text));
        }
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| QuarryError::new(ErrorCode::ProviderBadResponse).detail(e))?;
        let data = json["data"].as_array().ok_or_else(|| {
            QuarryError::new(ErrorCode::ProviderBadResponse).detail("embeddings reply has no data")
        })?;
        let mut out = Vec::with_capacity(data.len());
        for item in data {
            let v: Vec<f32> = item["embedding"]
                .as_array()
                .ok_or_else(|| {
                    QuarryError::new(ErrorCode::ProviderBadResponse).detail("item has no embedding")
                })?
                .iter()
                .filter_map(|n| n.as_f64().map(|f| f as f32))
                .collect();
            out.push(v);
        }
        Ok(out)
    }
}

#[async_trait]
impl LlmProvider for Gateway {
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.complete_with_cost(req).await.map(|(r, _)| r)
    }

    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent>>> {
        self.stream_events(req).await
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let model = self.router.embeddings_model().ok_or_else(|| {
            QuarryError::new(ErrorCode::ProviderUnavailable)
                .detail("no routing.embeddings model configured")
        })?;
        self.embed_with(model, texts).await
    }
}

/// Convenience for tests and the eval runner.
pub fn single_user_turn(model: &str, system: &str, question: &str) -> ChatRequest {
    ChatRequest::new(model, vec![Message::user(question)]).system(system)
}
