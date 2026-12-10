//! Wire translation. Each submodule knows one protocol and nothing about
//! Quarry's agent; conversion goes through `quarry_core::llm` only.

pub mod anthropic;
pub mod openai;

use quarry_core::llm::{ChatRequest, ChatResponse, StreamEvent};
use quarry_core::{ModelConfig, Protocol, Result};

/// Build the HTTP body for one chat call.
pub fn build_body(cfg: &ModelConfig, req: &ChatRequest, stream: bool) -> Result<serde_json::Value> {
    let mut body = match cfg.protocol {
        Protocol::Openai => openai::build_body(cfg, req, stream)?,
        Protocol::Anthropic => anthropic::build_body(cfg, req, stream)?,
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
