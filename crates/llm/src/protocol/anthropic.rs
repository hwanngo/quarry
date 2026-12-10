//! Anthropic-compatible `/v1/messages`.
//!
//! Differences from the OpenAI protocol that this module absorbs:
//!
//! * `system` is a top-level field, not a message.
//! * Tool results are `tool_result` content blocks inside a **user** message,
//!   and several results are batched into one message.
//! * Tool arguments are a real JSON object on the way out, but stream in as
//!   `input_json_delta` string fragments.
//! * Streaming is event-named (`content_block_start`, `message_delta`…) and
//!   input and output token counts arrive in two different events.

use quarry_core::llm::{ChatRequest, ChatResponse, FinishReason, StreamEvent, ToolChoice, Usage};
use quarry_core::message::{ContentBlock, Role};
use quarry_core::{ErrorCode, ModelConfig, QuarryError, Result, ToolCall};
use serde_json::{Value, json};

pub fn build_body(cfg: &ModelConfig, req: &ChatRequest, stream: bool) -> Result<Value> {
    let mut messages: Vec<Value> = Vec::new();
    // System prompts given as messages are hoisted to the top-level field.
    let mut system = req.system.clone();

    for m in &req.messages {
        match m.role {
            Role::System => {
                let text = m.text_content();
                system = Some(match system {
                    Some(s) if !s.is_empty() => format!("{s}\n\n{text}"),
                    _ => text,
                });
            }
            Role::User => {
                messages.push(json!({ "role": "user", "content": [{"type": "text", "text": m.text_content()}] }));
            }
            Role::Tool => {
                let blocks: Vec<Value> = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolResult(r) => Some(json!({
                            "type": "tool_result",
                            "tool_use_id": r.tool_call_id,
                            "content": r.content,
                            "is_error": r.is_error,
                        })),
                        _ => None,
                    })
                    .collect();
                if !blocks.is_empty() {
                    // Results ride on a user turn here, not a tool turn.
                    messages.push(json!({ "role": "user", "content": blocks }));
                }
            }
            Role::Assistant => {
                let mut blocks: Vec<Value> = Vec::new();
                for b in &m.content {
                    match b {
                        ContentBlock::Text { text } if !text.is_empty() => {
                            blocks.push(json!({"type": "text", "text": text}));
                        }
                        ContentBlock::ToolUse(c) => blocks.push(json!({
                            "type": "tool_use",
                            "id": c.id,
                            "name": c.name,
                            // A real object here, unlike the OpenAI protocol.
                            "input": c.arguments,
                        })),
                        _ => {}
                    }
                }
                if !blocks.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
        }
    }

    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": req.max_tokens.unwrap_or(cfg.max_output_tokens),
        "stream": stream,
    });
    let obj = body.as_object_mut().expect("just built");
    if let Some(s) = system.filter(|s| !s.is_empty()) {
        obj.insert("system".into(), json!(s));
    }
    if let Some(t) = req.temperature {
        obj.insert("temperature".into(), json!(t));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        obj.insert("tools".into(), Value::Array(tools));
        obj.insert(
            "tool_choice".into(),
            match req.tool_choice {
                ToolChoice::Auto => json!({"type": "auto"}),
                ToolChoice::Required => json!({"type": "any"}),
                ToolChoice::None => json!({"type": "none"}),
            },
        );
    }
    Ok(body)
}

fn finish_reason(raw: Option<&str>, has_calls: bool) -> FinishReason {
    match raw {
        Some("tool_use") => FinishReason::ToolUse,
        Some("max_tokens") => FinishReason::Length,
        Some("refusal") => FinishReason::Refusal,
        _ if has_calls => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

fn parse_usage(u: &Value) -> Usage {
    Usage {
        tokens_in: u["input_tokens"].as_u64().unwrap_or(0),
        tokens_out: u["output_tokens"].as_u64().unwrap_or(0),
        cached_in: u["cache_read_input_tokens"].as_u64().unwrap_or(0),
    }
}

pub fn parse_response(body: &Value) -> Result<ChatResponse> {
    if body["type"] == "error" {
        return Err(QuarryError::new(ErrorCode::ProviderBadResponse).detail(
            body["error"]["message"]
                .as_str()
                .unwrap_or("unknown provider error"),
        ));
    }
    let blocks = body["content"].as_array().ok_or_else(|| {
        QuarryError::new(ErrorCode::ProviderBadResponse).detail("response has no content blocks")
    })?;

    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => text.push_str(b["text"].as_str().unwrap_or_default()),
            Some("tool_use") => tool_calls.push(ToolCall {
                id: b["id"].as_str().unwrap_or_default().to_string(),
                name: b["name"].as_str().unwrap_or_default().to_string(),
                arguments: b["input"].clone(),
            }),
            _ => {}
        }
    }

    Ok(ChatResponse {
        text,
        finish_reason: finish_reason(body["stop_reason"].as_str(), !tool_calls.is_empty()),
        tool_calls,
        usage: parse_usage(&body["usage"]),
        model_id: body["model"].as_str().map(str::to_string),
        from_cache: false,
    })
}

#[derive(Debug, Default)]
struct BlockState {
    kind: String,
    id: String,
    name: String,
    json_buf: String,
}

#[derive(Debug, Default)]
pub struct AnthropicStreamDecoder {
    /// Only one content block is open at a time in this protocol.
    open: Option<BlockState>,
    pending_calls: Vec<ToolCall>,
    usage: Usage,
    finish: Option<FinishReason>,
    done_emitted: bool,
}

impl AnthropicStreamDecoder {
    pub fn push(&mut self, event_name: Option<&str>, data: &str) -> Result<Vec<StreamEvent>> {
        let data = data.trim();
        if data.is_empty() {
            return Ok(vec![]);
        }
        let v: Value = serde_json::from_str(data).map_err(|e| {
            QuarryError::new(ErrorCode::ProviderBadResponse)
                .detail(format!("bad SSE frame: {e}; frame was {data:.200}"))
        })?;
        // Prefer the payload's own `type`: the SSE event name is advisory and
        // some proxies drop it.
        let kind = v["type"].as_str().or(event_name).unwrap_or("");

        let mut out = Vec::new();
        match kind {
            "error" => {
                return Err(QuarryError::new(ErrorCode::ProviderBadResponse)
                    .detail(v["error"]["message"].as_str().unwrap_or("provider error")));
            }
            "message_start" => {
                // Input tokens are reported here, output tokens at the end.
                self.usage = parse_usage(&v["message"]["usage"]);
            }
            "content_block_start" => {
                let b = &v["content_block"];
                self.open = Some(BlockState {
                    kind: b["type"].as_str().unwrap_or_default().to_string(),
                    id: b["id"].as_str().unwrap_or_default().to_string(),
                    name: b["name"].as_str().unwrap_or_default().to_string(),
                    json_buf: String::new(),
                });
            }
            "content_block_delta" => {
                let d = &v["delta"];
                match d["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(t) = d["text"].as_str().filter(|s| !s.is_empty()) {
                            out.push(StreamEvent::Delta {
                                text: t.to_string(),
                            });
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = d["thinking"].as_str().filter(|s| !s.is_empty()) {
                            out.push(StreamEvent::ThinkingDelta {
                                text: t.to_string(),
                            });
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(b) = self.open.as_mut() {
                            b.json_buf
                                .push_str(d["partial_json"].as_str().unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(b) = self.open.take()
                    && b.kind == "tool_use"
                {
                    // Emit only now: the argument object is complete.
                    let args = if b.json_buf.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&b.json_buf).unwrap_or_else(|_| json!({}))
                    };
                    let call = ToolCall {
                        id: b.id,
                        name: b.name,
                        arguments: args,
                    };
                    self.pending_calls.push(call.clone());
                    out.push(StreamEvent::ToolCall(call));
                }
            }
            "message_delta" => {
                if let Some(r) = v["delta"]["stop_reason"].as_str() {
                    self.finish = Some(finish_reason(Some(r), !self.pending_calls.is_empty()));
                }
                if let Some(o) = v["usage"]["output_tokens"].as_u64() {
                    self.usage.tokens_out = o;
                }
            }
            "message_stop" => return Ok(self.finish()),
            _ => {}
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.done_emitted {
            return vec![];
        }
        self.done_emitted = true;
        vec![StreamEvent::Done {
            finish_reason: self.finish.unwrap_or(if self.pending_calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolUse
            }),
            usage: self.usage,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::message::{Message, ToolResult};

    fn cfg() -> ModelConfig {
        serde_json::from_value(json!({
            "name": "smart", "protocol": "anthropic",
            "base_url": "https://api.anthropic.com", "model": "some-model"
        }))
        .unwrap()
    }

    #[test]
    fn system_messages_are_hoisted_to_the_top_level_field() {
        let req = ChatRequest::new(
            "smart",
            vec![Message::system("be terse"), Message::user("hi")],
        )
        .system("you are Quarry");
        let body = build_body(&cfg(), &req, false).unwrap();
        assert_eq!(body["system"], "you are Quarry\n\nbe terse");
        // and are not left in the messages array
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn tool_results_batch_onto_one_user_turn() {
        let req = ChatRequest::new(
            "smart",
            vec![Message::tool_results(vec![
                ToolResult {
                    tool_call_id: "a".into(),
                    content: "1".into(),
                    is_error: false,
                },
                ToolResult {
                    tool_call_id: "b".into(),
                    content: "2".into(),
                    is_error: true,
                },
            ])],
        );
        let body = build_body(&cfg(), &req, false).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1, "both results ride one message");
        assert_eq!(
            msgs[0]["role"], "user",
            "tool_result is a user content block here"
        );
        assert_eq!(msgs[0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[0]["content"][1]["is_error"], true);
    }

    #[test]
    fn tool_input_goes_out_as_an_object_here() {
        let req = ChatRequest::new(
            "smart",
            vec![Message::assistant_calls(
                None,
                vec![ToolCall {
                    id: "t1".into(),
                    name: "run_sql".into(),
                    arguments: json!({"sql": "SELECT 1"}),
                }],
            )],
        );
        let body = build_body(&cfg(), &req, false).unwrap();
        let input = &body["messages"][0]["content"][0]["input"];
        assert!(
            input.is_object(),
            "unlike the OpenAI protocol, not a string"
        );
        assert_eq!(input["sql"], "SELECT 1");
    }

    #[test]
    fn required_tool_choice_maps_to_any() {
        let mut req = ChatRequest::new("smart", vec![Message::user("hi")]).tools(vec![
            quarry_core::ToolDecl {
                name: "t".into(),
                description: "d".into(),
                input_schema: json!({"type": "object"}),
            },
        ]);
        req.tool_choice = ToolChoice::Required;
        let body = build_body(&cfg(), &req, false).unwrap();
        assert_eq!(body["tool_choice"]["type"], "any");
    }

    #[test]
    fn streamed_tool_input_is_emitted_only_when_complete() {
        let mut d = AnthropicStreamDecoder::default();
        let frames: Vec<(&str, &str)> = vec![
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":11}}}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"run_sql"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{\"sql\":\"SEL"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"ECT 1\"}"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":0}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ];
        let mut events = Vec::new();
        for (name, data) in frames {
            events.extend(d.push(Some(name), data).unwrap());
        }
        let calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments["sql"], "SELECT 1");

        let Some(StreamEvent::Done {
            finish_reason,
            usage,
        }) = events.last()
        else {
            panic!("must end with Done");
        };
        assert_eq!(*finish_reason, FinishReason::ToolUse);
        // in from message_start, out from message_delta
        assert_eq!((usage.tokens_in, usage.tokens_out), (11, 9));
    }

    #[test]
    fn a_dropped_event_name_is_recovered_from_the_payload() {
        let mut d = AnthropicStreamDecoder::default();
        let out = d
            .push(
                None,
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#,
            )
            .unwrap();
        assert!(matches!(out[0], StreamEvent::Delta { .. }));
    }

    #[test]
    fn an_error_event_becomes_an_error() {
        let mut d = AnthropicStreamDecoder::default();
        let e = d
            .push(
                Some("error"),
                r#"{"type":"error","error":{"message":"overloaded"}}"#,
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ProviderBadResponse);
    }

    #[test]
    fn cache_reads_are_counted_separately() {
        let body = json!({
            "content": [{"type":"text","text":"hello"}],
            "stop_reason": "end_turn",
            "model": "some-model",
            "usage": {"input_tokens": 100, "output_tokens": 7, "cache_read_input_tokens": 80}
        });
        let r = parse_response(&body).unwrap();
        assert_eq!(r.usage.cached_in, 80);
        assert_eq!(r.text, "hello");
        assert_eq!(r.finish_reason, FinishReason::Stop);
    }
}
