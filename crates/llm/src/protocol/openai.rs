//! OpenAI-compatible `/chat/completions`.
//!
//! This one protocol reaches OpenAI, Ollama, llama.cpp server, llama-swap,
//! vLLM, LM Studio, Groq and OpenRouter. The dialect differences that matter
//! in practice are handled here:
//!
//! * `tool_calls[].function.arguments` is a JSON **string**, not an object,
//!   and local servers sometimes send it already-parsed — both are accepted.
//! * Streaming deltas carry tool-call fragments keyed by array `index`, not by
//!   id, and many servers send the id only on the first fragment.
//! * `usage` is absent from streams unless asked for; llama.cpp reports it in
//!   a final chunk, so we take it wherever it appears.

use quarry_core::llm::{ChatRequest, ChatResponse, FinishReason, StreamEvent, ToolChoice, Usage};
use quarry_core::message::{ContentBlock, Role};
use quarry_core::{ErrorCode, ModelConfig, QuarryError, Result, ToolCall};
use serde_json::{Value, json};

pub fn build_body(cfg: &ModelConfig, req: &ChatRequest, stream: bool) -> Result<Value> {
    let mut messages = Vec::new();

    if let Some(sys) = &req.system {
        messages.push(json!({ "role": "system", "content": sys }));
    }

    for m in &req.messages {
        match m.role {
            Role::Tool => {
                // One `role: "tool"` message per result; this protocol has no
                // way to batch them the way Anthropic does.
                for block in &m.content {
                    if let ContentBlock::ToolResult(r) = block {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": r.tool_call_id,
                            "content": r.content,
                        }));
                    }
                }
            }
            Role::Assistant => {
                let calls: Vec<Value> = m
                    .tool_calls()
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "type": "function",
                            "function": {
                                "name": c.name,
                                // Must be a string here, not an object.
                                "arguments": c.arguments.to_string(),
                            }
                        })
                    })
                    .collect();
                let text = m.text_content();
                let mut msg = json!({ "role": "assistant" });
                let obj = msg.as_object_mut().expect("just built");
                // `content: null` with tool_calls is what the spec wants; some
                // servers reject an empty string.
                obj.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text)
                    },
                );
                if !calls.is_empty() {
                    obj.insert("tool_calls".into(), Value::Array(calls));
                }
                messages.push(msg);
            }
            Role::System => messages.push(json!({ "role": "system", "content": m.text_content() })),
            Role::User => messages.push(json!({ "role": "user", "content": m.text_content() })),
        }
    }

    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": req.max_tokens.unwrap_or(cfg.max_output_tokens),
        "stream": stream,
    });
    let obj = body.as_object_mut().expect("just built");

    if let Some(t) = req.temperature {
        obj.insert("temperature".into(), json!(t));
    }
    if stream {
        // Without this, OpenAI omits usage from streams and the cost column
        // would read zero for every streamed run.
        obj.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect();
        obj.insert("tools".into(), Value::Array(tools));
        obj.insert(
            "tool_choice".into(),
            json!(match req.tool_choice {
                ToolChoice::Auto => "auto",
                ToolChoice::Required => "required",
                ToolChoice::None => "none",
            }),
        );
    }
    Ok(body)
}

/// Accept both the spec's JSON-string arguments and the object some local
/// servers send. An unparseable string becomes `{}` and schema validation then
/// reports the real problem to the model, which is more useful than a 500.
fn parse_arguments(raw: Option<&Value>) -> Value {
    match raw {
        Some(Value::String(s)) if s.trim().is_empty() => json!({}),
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
        Some(v) if v.is_object() => v.clone(),
        _ => json!({}),
    }
}

fn parse_usage(body: &Value) -> Usage {
    let u = &body["usage"];
    Usage {
        tokens_in: u["prompt_tokens"].as_u64().unwrap_or(0),
        tokens_out: u["completion_tokens"].as_u64().unwrap_or(0),
        cached_in: u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
    }
}

fn finish_reason(raw: Option<&str>, has_calls: bool) -> FinishReason {
    match raw {
        Some("tool_calls") | Some("function_call") => FinishReason::ToolUse,
        Some("length") | Some("max_tokens") => FinishReason::Length,
        Some("content_filter") => FinishReason::Refusal,
        // Some local servers report `stop` even when they emitted tool calls.
        _ if has_calls => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

pub fn parse_response(body: &Value) -> Result<ChatResponse> {
    if let Some(err) = body.get("error").filter(|e| !e.is_null()) {
        return Err(QuarryError::new(ErrorCode::ProviderBadResponse).detail(err.to_string()));
    }
    let choice = body["choices"].get(0).ok_or_else(|| {
        QuarryError::new(ErrorCode::ProviderBadResponse).detail("response has no choices")
    })?;
    let msg = &choice["message"];

    let tool_calls: Vec<ToolCall> = msg["tool_calls"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let name = c["function"]["name"].as_str()?.to_string();
                    Some(ToolCall {
                        id: c["id"].as_str().unwrap_or(&name).to_string(),
                        name,
                        arguments: parse_arguments(c["function"].get("arguments")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(ChatResponse {
        text: msg["content"].as_str().unwrap_or_default().to_string(),
        finish_reason: finish_reason(choice["finish_reason"].as_str(), !tool_calls.is_empty()),
        tool_calls,
        usage: parse_usage(body),
        model_id: body["model"].as_str().map(str::to_string),
        from_cache: false,
    })
}

/// Partially received tool call, keyed by the delta's array index.
#[derive(Debug, Default)]
struct PartialCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

#[derive(Debug, Default)]
pub struct OpenaiStreamDecoder {
    /// Index -> partial call. A `Vec` because providers number from 0 densely.
    calls: Vec<PartialCall>,
    usage: Usage,
    finish: Option<FinishReason>,
    done_emitted: bool,
}

impl OpenaiStreamDecoder {
    pub fn push(&mut self, data: &str) -> Result<Vec<StreamEvent>> {
        let data = data.trim();
        if data.is_empty() {
            return Ok(vec![]);
        }
        if data == "[DONE]" {
            return Ok(self.finish());
        }
        let chunk: Value = serde_json::from_str(data).map_err(|e| {
            QuarryError::new(ErrorCode::ProviderBadResponse)
                .detail(format!("bad SSE frame: {e}; frame was {data:.200}"))
        })?;
        if let Some(err) = chunk.get("error").filter(|e| !e.is_null()) {
            return Err(QuarryError::new(ErrorCode::ProviderBadResponse).detail(err.to_string()));
        }

        // Usage can arrive on a chunk with no choices at all.
        if chunk.get("usage").is_some_and(|u| !u.is_null()) {
            self.usage = parse_usage(&chunk);
        }

        let mut out = Vec::new();
        let Some(choice) = chunk["choices"].get(0) else {
            return Ok(out);
        };
        let delta = &choice["delta"];

        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            out.push(StreamEvent::Delta {
                text: text.to_string(),
            });
        }
        // Reasoning field name is not standardised; accept the two in the wild.
        for field in ["reasoning_content", "reasoning"] {
            if let Some(text) = delta[field].as_str().filter(|s| !s.is_empty()) {
                out.push(StreamEvent::ThinkingDelta {
                    text: text.to_string(),
                });
            }
        }

        if let Some(frags) = delta["tool_calls"].as_array() {
            for frag in frags {
                let idx = frag["index"].as_u64().unwrap_or(0) as usize;
                if self.calls.len() <= idx {
                    self.calls.resize_with(idx + 1, PartialCall::default);
                }
                let slot = &mut self.calls[idx];
                if let Some(id) = frag["id"].as_str().filter(|s| !s.is_empty()) {
                    slot.id = Some(id.to_string());
                }
                if let Some(name) = frag["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                    slot.name = Some(name.to_string());
                }
                if let Some(a) = frag["function"]["arguments"].as_str() {
                    slot.arguments.push_str(a);
                }
            }
        }

        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(finish_reason(Some(reason), !self.calls.is_empty()));
            // Do not emit `Done` yet: the usage chunk usually comes after this.
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.done_emitted {
            return vec![];
        }
        self.done_emitted = true;
        let mut out = Vec::new();
        for call in std::mem::take(&mut self.calls) {
            let Some(name) = call.name else { continue };
            let args = if call.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}))
            };
            out.push(StreamEvent::ToolCall(ToolCall {
                id: call.id.unwrap_or_else(|| name.clone()),
                name,
                arguments: args,
            }));
        }
        let has_calls = out.iter().any(|e| matches!(e, StreamEvent::ToolCall(_)));
        out.push(StreamEvent::Done {
            finish_reason: self.finish.unwrap_or(if has_calls {
                FinishReason::ToolUse
            } else {
                FinishReason::Stop
            }),
            usage: self.usage,
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::message::{Message, ToolResult};

    #[test]
    fn arguments_go_out_as_a_json_string() {
        let cfg: ModelConfig = serde_json::from_value(json!({
            "name": "local", "protocol": "openai",
            "base_url": "http://localhost:11435/v1", "model": "qwen"
        }))
        .unwrap();
        let req = ChatRequest::new(
            "local",
            vec![
                Message::user("how many orders?"),
                Message::assistant_calls(
                    None,
                    vec![ToolCall {
                        id: "c1".into(),
                        name: "run_sql".into(),
                        arguments: json!({"sql": "SELECT count(*) FROM orders"}),
                    }],
                ),
                Message::tool_results(vec![ToolResult {
                    tool_call_id: "c1".into(),
                    content: "42".into(),
                    is_error: false,
                }]),
            ],
        );
        let body = build_body(&cfg, &req, false).unwrap();
        let args = &body["messages"][1]["tool_calls"][0]["function"]["arguments"];
        assert!(args.is_string(), "the spec wants a string, not an object");
        assert!(args.as_str().unwrap().contains("SELECT count(*)"));
        assert_eq!(body["messages"][2]["role"], "tool");
        assert_eq!(body["messages"][2]["tool_call_id"], "c1");
    }

    #[test]
    fn streams_ask_for_usage_or_cost_reads_zero() {
        let cfg: ModelConfig = serde_json::from_value(json!({
            "name": "l", "protocol": "openai", "base_url": "http://x/v1", "model": "m"
        }))
        .unwrap();
        let body = build_body(
            &cfg,
            &ChatRequest::new("l", vec![Message::user("hi")]),
            true,
        )
        .unwrap();
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn extra_body_reaches_the_server() {
        let cfg: ModelConfig = serde_json::from_value(json!({
            "name": "l", "protocol": "openai", "base_url": "http://x/v1", "model": "m",
            "extra_body": {"cache_prompt": true, "top_k": 40}
        }))
        .unwrap();
        let body = super::super::build_body(
            &cfg,
            &ChatRequest::new("l", vec![Message::user("hi")]),
            false,
        )
        .unwrap();
        assert_eq!(body["cache_prompt"], true);
        assert_eq!(body["top_k"], 40);
    }

    #[test]
    fn object_arguments_from_a_local_server_are_accepted() {
        // Not spec-compliant, but llama.cpp and some vLLM builds do this.
        let body = json!({
            "model": "qwen",
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"content": null, "tool_calls": [{
                    "id": "call_1",
                    "function": {"name": "run_sql", "arguments": {"sql": "SELECT 1"}}
                }]}
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        });
        let r = parse_response(&body).unwrap();
        assert_eq!(r.tool_calls[0].arguments["sql"], "SELECT 1");
        assert_eq!(r.finish_reason, FinishReason::ToolUse);
        assert_eq!(r.usage.tokens_in, 10);
    }

    #[test]
    fn malformed_arguments_become_an_empty_object_not_a_panic() {
        let body = json!({
            "choices": [{"message": {"tool_calls": [{
                "id": "c", "function": {"name": "run_sql", "arguments": "{\"sql\": "}
            }]}}]
        });
        let r = parse_response(&body).unwrap();
        assert_eq!(r.tool_calls[0].arguments, json!({}));
    }

    #[test]
    fn a_stop_reason_with_tool_calls_is_still_tool_use() {
        // Several local servers report `stop` alongside tool calls; trusting
        // it would end the agent loop before the tool ever ran.
        let body = json!({
            "choices": [{"finish_reason": "stop", "message": {"tool_calls": [{
                "id": "c", "function": {"name": "t", "arguments": "{}"}
            }]}}]
        });
        assert_eq!(
            parse_response(&body).unwrap().finish_reason,
            FinishReason::ToolUse
        );
    }

    #[test]
    fn a_tool_call_split_across_frames_is_emitted_once_and_whole() {
        let mut d = OpenaiStreamDecoder::default();
        let frames = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"run_sql","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"sql\":\"SE"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"LECT 1\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
            "[DONE]",
        ];
        let mut events = Vec::new();
        for f in frames {
            events.extend(d.push(f).unwrap());
        }
        let calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1, "exactly one whole call");
        assert_eq!(calls[0].arguments["sql"], "SELECT 1");

        let Some(StreamEvent::Done {
            finish_reason,
            usage,
        }) = events.last()
        else {
            panic!("stream must end with Done");
        };
        assert_eq!(*finish_reason, FinishReason::ToolUse);
        assert_eq!(
            usage.tokens_in, 7,
            "usage chunk arrives after finish_reason"
        );
    }

    #[test]
    fn two_parallel_tool_calls_stay_separate() {
        let mut d = OpenaiStreamDecoder::default();
        d.push(
            r#"{"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"a","function":{"name":"x","arguments":"{}"}},
            {"index":1,"id":"b","function":{"name":"y","arguments":"{}"}}]}}]}"#,
        )
        .unwrap();
        let out = d.finish();
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, StreamEvent::ToolCall(_)))
                .count(),
            2
        );
    }

    #[test]
    fn a_closed_body_without_done_still_terminates() {
        let mut d = OpenaiStreamDecoder::default();
        d.push(r#"{"choices":[{"delta":{"content":"hi"}}]}"#)
            .unwrap();
        let out = d.finish();
        assert!(matches!(out.last(), Some(StreamEvent::Done { .. })));
        // And never twice, or the API would send two SSE terminators.
        assert!(d.finish().is_empty());
    }

    #[test]
    fn a_provider_error_frame_becomes_an_error() {
        let mut d = OpenaiStreamDecoder::default();
        let err = d
            .push(r#"{"error":{"message":"context length exceeded"}}"#)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderBadResponse);
    }
}
