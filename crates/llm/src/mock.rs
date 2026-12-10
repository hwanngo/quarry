//! A mock model server that speaks both wire protocols.
//!
//! This is the piece that makes CI deterministic and free. It is a real HTTP
//! server, not a stubbed trait, so tests exercise the actual request building,
//! SSE framing and decoding — the parts most likely to break. Swapping it in
//! is a `base_url` change, exactly like swapping Anthropic for llama.cpp.
//!
//! Scripts are matched on a substring of the latest user message, which keeps
//! a test's expectations next to the question it is about. An unmatched
//! question is an explicit 404 rather than a generic answer: a silent default
//! would let a test pass while asking something nobody scripted.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router as AxumRouter;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use parking_lot::Mutex;
use serde_json::{Value, json};

/// One scripted reply.
#[derive(Debug, Clone)]
pub struct Scripted {
    /// Lower-cased substring that must appear in the last message of the
    /// conversation — a user turn on the first step, a tool result after that.
    /// Empty matches anything (useful as a final catch-all).
    pub when_contains: String,
    pub reply: MockReply,
    /// A reusable script is never consumed and is matched only after every
    /// single-use one, so it acts as a standing reply. A suite of fifty eval
    /// cases needs one of these, not fifty copies of the same line.
    pub reusable: bool,
    /// Replies are consumed in order, so a multi-step agent run can be
    /// scripted turn by turn against the same question.
    pub consumed: bool,
}

#[derive(Debug, Clone)]
pub enum MockReply {
    Text {
        text: String,
        tokens_in: u64,
        tokens_out: u64,
    },
    ToolCall {
        name: String,
        arguments: Value,
        tokens_in: u64,
        tokens_out: u64,
    },
    /// Return an HTTP error, to exercise retry and classification.
    Error { status: u16, body: String },
    /// Accept the request, then take this long before answering. For the
    /// bounds: a provider that is slow rather than broken, which is the case
    /// a connect timeout does not cover.
    Slow { after_ms: u64, then: Box<MockReply> },
}

impl MockReply {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            tokens_in: 20,
            tokens_out: 8,
        }
    }

    pub fn tool(name: impl Into<String>, arguments: Value) -> Self {
        Self::ToolCall {
            name: name.into(),
            arguments,
            tokens_in: 30,
            tokens_out: 12,
        }
    }

    /// Answer this reply, but only after `ms`.
    pub fn delay_ms(self, ms: u64) -> Self {
        Self::Slow {
            after_ms: ms,
            then: Box::new(self),
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    script: Vec<Scripted>,
    /// Every request body received, for assertions about what we sent.
    requests: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct MockModelServer {
    inner: Arc<Mutex<Inner>>,
    addr: SocketAddr,
}

impl MockModelServer {
    /// Bind to an ephemeral port and serve until the process ends.
    pub async fn start() -> Self {
        let inner = Arc::new(Mutex::new(Inner::default()));
        let app = AxumRouter::new()
            .route("/v1/chat/completions", post(openai_chat))
            .route("/v1/messages", post(anthropic_messages))
            .route("/v1/embeddings", post(embeddings))
            .route("/v1/models", get(models))
            .route("/health", get(|| async { "ok" }))
            .with_state(inner.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind an ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { inner, addr }
    }

    /// `base_url` for an OpenAI-compatible model config.
    pub fn openai_base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    /// `base_url` for an Anthropic-compatible model config. The protocol
    /// appends `/v1/messages` itself, so the base carries no `/v1`.
    pub fn anthropic_base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// A two-model `Config` pointing at this server, with the cache off.
    ///
    /// Every test that wants a working gateway needs exactly this, and a copy
    /// per test file is a copy to keep in step with the config schema.
    /// The cache is off because a test that scripts two different replies to
    /// the same question would otherwise get the first one twice.
    pub fn config(&self) -> quarry_core::Config {
        let yaml = serde_json::to_string(&serde_json::json!({
            "models": [
                // Priced, so a test can tell a real cost from a zero: a
                // free model makes "the cost is 0.00" indistinguishable from
                // a cost that failed to decode and defaulted.
                {"name": "fast", "protocol": "openai",
                 "base_url": self.openai_base_url(), "model": "mock-fast",
                 "price_in_per_mtok": 1.0, "price_out_per_mtok": 2.0},
                {"name": "smart", "protocol": "openai",
                 "base_url": self.openai_base_url(), "model": "mock-smart",
                 "price_in_per_mtok": 10.0, "price_out_per_mtok": 20.0}
            ],
            "routing": {"default": "fast", "hard_questions": "smart"},
            "cache": {"enabled": false}
        }))
        .expect("the mock config serialises");
        quarry_core::Config::from_yaml(&yaml).expect("the mock config is valid")
    }

    pub fn script(&self, when_contains: &str, reply: MockReply) -> &Self {
        self.inner.lock().script.push(Scripted {
            when_contains: when_contains.to_lowercase(),
            reply,
            reusable: false,
            consumed: false,
        });
        self
    }

    /// A standing reply to anything no single-use script matched, which stays
    /// available however many times it is used.
    ///
    /// `script_any` is consumed after one call, which is right when scripting
    /// the steps of one run; this is for the other case, where many
    /// independent runs should all get the same answer.
    pub fn script_always(&self, reply: MockReply) -> &Self {
        self.inner.lock().script.push(Scripted {
            when_contains: String::new(),
            reply,
            reusable: true,
            consumed: false,
        });
        self
    }

    /// Reply to anything not otherwise matched.
    pub fn script_any(&self, reply: MockReply) -> &Self {
        self.script("", reply)
    }

    pub fn requests(&self) -> Vec<Value> {
        self.inner.lock().requests.clone()
    }

    pub fn last_request(&self) -> Option<Value> {
        self.inner.lock().requests.last().cloned()
    }

    pub fn reset(&self) {
        let mut g = self.inner.lock();
        g.script.clear();
        g.requests.clear();
    }
}

/// Latest user text, across both protocols' message shapes.
/// The text of the LAST message, whatever its role.
///
/// Scripting a multi-step agent run means replying to what the model just
/// received, and that is usually a tool result rather than a user turn. Both
/// protocols are covered: OpenAI puts a tool result in a `tool` message with
/// a string `content`, Anthropic puts it in a `user` message holding
/// `tool_result` blocks whose payload is under `content`.
fn last_turn_text(body: &Value) -> String {
    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    let Some(m) = msgs.last() else {
        return String::new();
    };
    text_of(&m["content"])
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| match b {
                Value::String(s) => s.clone(),
                _ => {
                    // `text` for a text block, `content` for a tool_result
                    // block, which may itself be a string or more blocks.
                    let mut parts = Vec::new();
                    if let Some(s) = b["text"].as_str() {
                        parts.push(s.to_string());
                    }
                    if !b["content"].is_null() {
                        parts.push(text_of(&b["content"]));
                    }
                    parts.join(" ")
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn take_reply(inner: &Arc<Mutex<Inner>>, body: &Value) -> Option<MockReply> {
    let turn = last_turn_text(body).to_lowercase();
    let mut g = inner.lock();
    g.requests.push(body.clone());
    // Single-use scripts first, in order; a standing reply only if none of
    // them matched, so adding one does not shadow the specific ones.
    let matches = |s: &Scripted| s.when_contains.is_empty() || turn.contains(&s.when_contains);
    let idx = g
        .script
        .iter()
        .position(|s| !s.reusable && !s.consumed && matches(s))
        .or_else(|| g.script.iter().position(|s| s.reusable && matches(s)))?;
    if !g.script[idx].reusable {
        g.script[idx].consumed = true;
    }
    Some(g.script[idx].reply.clone())
}

/// Wait out a `Slow` reply and hand back what it wraps.
///
/// Done once, at each handler's entry, so every path below sees a plain
/// reply — including the error and streaming paths, where a slow error and a
/// slow stream are both things a real provider does.
async fn settle(reply: MockReply) -> MockReply {
    match reply {
        MockReply::Slow { after_ms, then } => {
            tokio::time::sleep(std::time::Duration::from_millis(after_ms)).await;
            // One level only: nesting delays would be a test writing a test.
            *then
        }
        other => other,
    }
}

fn unscripted(body: &Value) -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({
            "error": {
                "message": format!(
                    "mock model server has no script for: {:?}",
                    last_turn_text(body)
                ),
                "type": "mock_unscripted"
            }
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------- OpenAI ----

async fn openai_chat(
    State(inner): State<Arc<Mutex<Inner>>>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let streaming = body["stream"].as_bool().unwrap_or(false);
    let Some(reply) = take_reply(&inner, &body) else {
        return unscripted(&body);
    };
    let reply = settle(reply).await;
    if let MockReply::Error { status, body: b } = reply {
        return (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            b,
        )
            .into_response();
    }
    if streaming {
        openai_stream(reply)
    } else {
        axum::Json(openai_whole(reply)).into_response()
    }
}

fn openai_whole(reply: MockReply) -> Value {
    match reply {
        MockReply::Text {
            text,
            tokens_in,
            tokens_out,
        } => json!({
            "id": "mock-1", "model": "mock",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": text}}],
            "usage": {"prompt_tokens": tokens_in, "completion_tokens": tokens_out}
        }),
        MockReply::ToolCall {
            name,
            arguments,
            tokens_in,
            tokens_out,
        } => json!({
            "id": "mock-1", "model": "mock",
            "choices": [{"index": 0, "finish_reason": "tool_calls",
                "message": {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_mock_1", "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]}}],
            "usage": {"prompt_tokens": tokens_in, "completion_tokens": tokens_out}
        }),
        MockReply::Error { .. } => unreachable!("handled before"),
        // `settle` unwraps this at the handler's entry.
        MockReply::Slow { .. } => unreachable!("settled before"),
    }
}

/// Deliberately chunked: text goes out a few characters at a time and tool
/// arguments are split mid-JSON, because that is where real decoders break.
fn openai_stream(reply: MockReply) -> Response {
    let frames: Vec<String> = match reply {
        MockReply::Text {
            text,
            tokens_in,
            tokens_out,
        } => {
            let mut v: Vec<String> = chunks(&text, 5)
                .into_iter()
                .map(|c| json!({"choices":[{"delta":{"content": c}}]}).to_string())
                .collect();
            v.push(json!({"choices":[{"delta":{},"finish_reason":"stop"}]}).to_string());
            v.push(
                json!({"choices":[],"usage":{"prompt_tokens":tokens_in,"completion_tokens":tokens_out}})
                    .to_string(),
            );
            v
        }
        MockReply::ToolCall {
            name,
            arguments,
            tokens_in,
            tokens_out,
        } => {
            let args = arguments.to_string();
            let mut v = vec![
                json!({"choices":[{"delta":{"tool_calls":[{
                    "index":0,"id":"call_mock_1",
                    "function":{"name": name, "arguments": ""}}]}}]})
                .to_string(),
            ];
            for c in chunks(&args, 7) {
                v.push(
                    json!({"choices":[{"delta":{"tool_calls":[{
                        "index":0,"function":{"arguments": c}}]}}]})
                    .to_string(),
                );
            }
            v.push(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}).to_string());
            v.push(
                json!({"choices":[],"usage":{"prompt_tokens":tokens_in,"completion_tokens":tokens_out}})
                    .to_string(),
            );
            v
        }
        MockReply::Error { .. } => unreachable!("handled before"),
        // `settle` unwraps this at the handler's entry.
        MockReply::Slow { .. } => unreachable!("settled before"),
    };
    sse_of(
        frames
            .into_iter()
            .map(|d| (None, d))
            .chain(std::iter::once((None, "[DONE]".to_string()))),
    )
}

// ------------------------------------------------------------- Anthropic ----

async fn anthropic_messages(
    State(inner): State<Arc<Mutex<Inner>>>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let streaming = body["stream"].as_bool().unwrap_or(false);
    let Some(reply) = take_reply(&inner, &body) else {
        return unscripted(&body);
    };
    let reply = settle(reply).await;
    if let MockReply::Error { status, body: b } = reply {
        return (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            b,
        )
            .into_response();
    }
    if streaming {
        anthropic_stream(reply)
    } else {
        axum::Json(anthropic_whole(reply)).into_response()
    }
}

fn anthropic_whole(reply: MockReply) -> Value {
    match reply {
        MockReply::Text {
            text,
            tokens_in,
            tokens_out,
        } => json!({
            "id": "msg_mock", "type": "message", "role": "assistant", "model": "mock",
            "content": [{"type": "text", "text": text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": tokens_in, "output_tokens": tokens_out}
        }),
        MockReply::ToolCall {
            name,
            arguments,
            tokens_in,
            tokens_out,
        } => json!({
            "id": "msg_mock", "type": "message", "role": "assistant", "model": "mock",
            "content": [{"type": "tool_use", "id": "toolu_mock_1", "name": name, "input": arguments}],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": tokens_in, "output_tokens": tokens_out}
        }),
        MockReply::Error { .. } => unreachable!("handled before"),
        // `settle` unwraps this at the handler's entry.
        MockReply::Slow { .. } => unreachable!("settled before"),
    }
}

fn anthropic_stream(reply: MockReply) -> Response {
    let mut frames: Vec<(Option<&'static str>, String)> = Vec::new();
    let (tin, tout) = match &reply {
        MockReply::Text {
            tokens_in,
            tokens_out,
            ..
        }
        | MockReply::ToolCall {
            tokens_in,
            tokens_out,
            ..
        } => (*tokens_in, *tokens_out),
        MockReply::Error { .. } => unreachable!("handled before"),
        // `settle` unwraps this at the handler's entry.
        MockReply::Slow { .. } => unreachable!("settled before"),
    };
    frames.push((
        Some("message_start"),
        json!({"type":"message_start","message":{"usage":{"input_tokens":tin}}}).to_string(),
    ));

    match reply {
        MockReply::Text { text, .. } => {
            frames.push((
                Some("content_block_start"),
                json!({"type":"content_block_start","index":0,
                       "content_block":{"type":"text","text":""}})
                .to_string(),
            ));
            for c in chunks(&text, 5) {
                frames.push((
                    Some("content_block_delta"),
                    json!({"type":"content_block_delta","index":0,
                           "delta":{"type":"text_delta","text":c}})
                    .to_string(),
                ));
            }
            frames.push((
                Some("content_block_stop"),
                json!({"type":"content_block_stop","index":0}).to_string(),
            ));
            frames.push((
                Some("message_delta"),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
                       "usage":{"output_tokens":tout}})
                .to_string(),
            ));
        }
        MockReply::ToolCall {
            name, arguments, ..
        } => {
            frames.push((
                Some("content_block_start"),
                json!({"type":"content_block_start","index":0,
                       "content_block":{"type":"tool_use","id":"toolu_mock_1","name":name}})
                .to_string(),
            ));
            for c in chunks(&arguments.to_string(), 7) {
                frames.push((
                    Some("content_block_delta"),
                    json!({"type":"content_block_delta","index":0,
                           "delta":{"type":"input_json_delta","partial_json":c}})
                    .to_string(),
                ));
            }
            frames.push((
                Some("content_block_stop"),
                json!({"type":"content_block_stop","index":0}).to_string(),
            ));
            frames.push((
                Some("message_delta"),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},
                       "usage":{"output_tokens":tout}})
                .to_string(),
            ));
        }
        MockReply::Error { .. } => unreachable!("handled before"),
        // `settle` unwraps this at the handler's entry.
        MockReply::Slow { .. } => unreachable!("settled before"),
    }
    frames.push((
        Some("message_stop"),
        json!({"type":"message_stop"}).to_string(),
    ));
    sse_of(frames.into_iter())
}

// ------------------------------------------------------------ embeddings ----

/// Deterministic pseudo-embeddings: a hash of the text spread over 384 dims
/// and L2-normalised. Not semantic, but stable and free — exactly what a CI
/// retrieval test needs, since the assertion is about plumbing and ranking
/// mechanics, not about the model's semantics.
async fn embeddings(axum::Json(body): axum::Json<Value>) -> Response {
    const DIM: usize = 384;
    let inputs: Vec<String> = match &body["input"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => vec![],
    };
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let mut v = vec![0f32; DIM];
            // Token-level hashing so texts sharing words land near each other.
            for word in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
                if word.is_empty() {
                    continue;
                }
                let mut h: u64 = 1469598103934665603;
                for b in word.as_bytes() {
                    h ^= *b as u64;
                    h = h.wrapping_mul(1099511628211);
                }
                v[(h % DIM as u64) as usize] += 1.0;
            }
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
            let v: Vec<f32> = v.into_iter().map(|x| x / norm).collect();
            json!({"object": "embedding", "index": i, "embedding": v})
        })
        .collect();
    axum::Json(
        json!({"object": "list", "data": data, "model": "mock-embed",
                      "usage": {"prompt_tokens": inputs.len() as u64 * 4}}),
    )
    .into_response()
}

async fn models() -> Response {
    axum::Json(json!({"object": "list", "data": [
        {"id": "mock", "object": "model", "capabilities": {"function_calling": true}}
    ]}))
    .into_response()
}

// ----------------------------------------------------------------- utils ----

fn chunks(s: &str, size: usize) -> Vec<String> {
    // Char boundaries, not byte slices: Vietnamese text is multi-byte and
    // splitting mid-codepoint would produce invalid UTF-8 frames.
    let chars: Vec<char> = s.chars().collect();
    chars
        .chunks(size.max(1))
        .map(|c| c.iter().collect())
        .collect()
}

fn sse_of(frames: impl Iterator<Item = (Option<&'static str>, String)>) -> Response {
    let events: Vec<Result<Event, std::convert::Infallible>> = frames
        .map(|(name, data)| {
            let mut e = Event::default().data(data);
            if let Some(n) = name {
                e = e.event(n);
            }
            Ok(e)
        })
        .collect();
    Sse::new(tokio_stream::iter(events)).into_response()
}
