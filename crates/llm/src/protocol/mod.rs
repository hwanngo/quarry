//! Wire translation. Each submodule knows one protocol and nothing about
//! Quarry's agent; conversion goes through `quarry_core::llm` only.

pub mod anthropic;
pub mod cli;
pub mod openai;

use quarry_core::llm::{ChatRequest, ChatResponse, StreamEvent};
use quarry_core::{ModelConfig, Protocol, Result};

/// Build the HTTP body for one chat call.
pub fn build_body(cfg: &ModelConfig, req: &ChatRequest, stream: bool) -> Result<serde_json::Value> {
    let mut body = match cfg.protocol {
        Protocol::Openai => openai::build_body(cfg, req, stream)?,
        Protocol::Anthropic => anthropic::build_body(cfg, req, stream)?,
        Protocol::Cli => return Err(not_http(cfg, "build a request body")),
    };
    // Server-specific knobs (`n_predict`, `top_k`, `cache_prompt`…) pass
    // straight through so a llama.cpp build can be tuned from config alone.
    if let Some(map) = body.as_object_mut() {
        for (k, v) in &cfg.extra_body {
            map.insert(k.clone(), v.clone());
        }
    }
    Ok(body)
}

/// Headers a provider needs beyond `content-type`.
pub fn auth_headers(cfg: &ModelConfig) -> Vec<(&'static str, String)> {
    let Some(key) = cfg.api_key() else {
        // Local servers normally need no key at all.
        return vec![];
    };
    match cfg.protocol {
        Protocol::Cli => Vec::new(),
        Protocol::Openai => vec![("authorization", format!("Bearer {key}"))],
        Protocol::Anthropic => {
            vec![
                ("x-api-key", key),
                ("anthropic-version", "2023-06-01".to_string()),
            ]
        }
    }
}

pub fn parse_response(cfg: &ModelConfig, body: &serde_json::Value) -> Result<ChatResponse> {
    match cfg.protocol {
        Protocol::Openai => openai::parse_response(body),
        Protocol::Anthropic => anthropic::parse_response(body),
        Protocol::Cli => Err(not_http(cfg, "parse an HTTP response")),
    }
}

/// Incremental decoder over SSE `data:` payloads.
///
/// Both protocols split a tool call across many frames, so a decoder must
/// accumulate argument fragments and only emit `StreamEvent::ToolCall` once
/// the arguments parse. The agent must never receive half an argument object.
#[derive(Debug)]
pub enum StreamDecoder {
    Openai(openai::OpenaiStreamDecoder),
    Anthropic(anthropic::AnthropicStreamDecoder),
}

impl StreamDecoder {
    pub fn new(protocol: Protocol) -> Self {
        match protocol {
            Protocol::Openai => Self::Openai(openai::OpenaiStreamDecoder::default()),
            Protocol::Anthropic => Self::Anthropic(anthropic::AnthropicStreamDecoder::default()),
            // Unreachable: the gateway never opens a stream for a command,
            // because a `-p` run returns once, at the end.
            Protocol::Cli => Self::Openai(openai::OpenaiStreamDecoder::default()),
        }
    }

    /// Feed one SSE frame. Returns zero or more events.
    pub fn push(&mut self, event_name: Option<&str>, data: &str) -> Result<Vec<StreamEvent>> {
        match self {
            Self::Openai(d) => d.push(data),
            Self::Anthropic(d) => d.push(event_name, data),
        }
    }

    /// Called when the HTTP body ends. Flushes anything still buffered, so a
    /// provider that closes without a terminal frame still yields `Done`.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        match self {
            Self::Openai(d) => d.finish(),
            Self::Anthropic(d) => d.finish(),
        }
    }
}

/// A command-backed model reached a code path that only makes sense over
/// HTTP. The gateway is supposed to branch before here, so this is a bug
/// report rather than a user-facing failure — named clearly so whoever
/// added the path knows what they missed.
fn not_http(cfg: &quarry_core::ModelConfig, what: &str) -> quarry_core::QuarryError {
    quarry_core::QuarryError::new(quarry_core::ErrorCode::Internal)
        .param("model", &cfg.name)
        .detail(format!(
            "asked to {what} for protocol `cli`, which talks to a process"
        ))
}
