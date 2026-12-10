//! Fallback tool calling for models with no native support.
//!
//! Plenty of local GGUF builds ignore the `tools` field. For those the gateway
//! describes the tools in the system prompt, asks for one JSON object, and
//! parses it back into a `ToolCall`. Models wrap JSON in prose and fences
//! constantly, so the extractor has to be forgiving about the wrapper while
//! staying strict about the shape.

use quarry_core::llm::ToolDecl;
use quarry_core::{ErrorCode, QuarryError, Result, ToolCall};
use serde_json::Value;

/// System-prompt section describing the tools and the required reply shape.
pub fn describe_tools(tools: &[ToolDecl]) -> String {
    let mut s = String::from(
        "You can use tools. To use one, reply with ONE JSON object and nothing \
         else:\n{\"tool\": \"<name>\", \"arguments\": { ... }}\n\
         To answer the user directly instead, reply with:\n\
         {\"answer\": \"<your answer>\"}\n\nAvailable tools:\n",
    );
    for t in tools {
        s.push_str(&format!(
            "\n- {}: {}\n  arguments schema: {}\n",
            t.name,
            t.description,
            serde_json::to_string(&t.input_schema).unwrap_or_default()
        ));
    }
    s
}

/// What the model decided, parsed out of its text reply.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonDecision {
    Call(ToolCall),
    Answer(String),
}

/// Pull the first balanced JSON object out of a reply, tolerating ```json
/// fences and surrounding prose.
fn extract_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;

    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(s) = start
                {
                    return text.get(s..=i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse a reply into a decision, checking the tool name against what we
/// advertised. An unknown name is reported so the agent can hand the mistake
/// back for one repair attempt.
pub fn parse_decision(text: &str, tools: &[ToolDecl], call_id: &str) -> Result<JsonDecision> {
    let raw = extract_object(text).ok_or_else(|| {
        QuarryError::new(ErrorCode::ProviderBadResponse)
            .detail("model replied without a JSON object; expected {\"tool\":…} or {\"answer\":…}")
    })?;
    let v: Value = serde_json::from_str(raw).map_err(|e| {
        QuarryError::new(ErrorCode::ProviderBadResponse)
            .detail(format!("model JSON did not parse: {e}"))
    })?;

    if let Some(answer) = v.get("answer").and_then(Value::as_str) {
        return Ok(JsonDecision::Answer(answer.to_string()));
    }

    // Accept the three spellings models reach for.
    let name = ["tool", "tool_name", "name"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .ok_or_else(|| {
            QuarryError::new(ErrorCode::ProviderBadResponse)
                .detail("JSON object had neither `answer` nor `tool`")
        })?;

    if !tools.iter().any(|t| t.name == name) {
        return Err(QuarryError::new(ErrorCode::ToolNotFound)
            .param("tool", name)
            .detail(format!(
                "no tool named '{name}'; available: {}",
                tools
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
    }

    let arguments = ["arguments", "args", "input", "parameters"]
        .iter()
        .find_map(|k| v.get(*k).cloned())
        .unwrap_or_else(|| serde_json::json!({}));

    Ok(JsonDecision::Call(ToolCall {
        id: call_id.to_string(),
        name: name.to_string(),
        arguments,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<ToolDecl> {
        vec![ToolDecl {
            name: "run_sql".into(),
            description: "Run one read-only SELECT".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"sql":{"type":"string"}}}),
        }]
    }

    #[test]
    fn a_fenced_object_with_prose_around_it_still_parses() {
        let reply = "Sure, I'll check that.\n```json\n{\"tool\": \"run_sql\", \
                     \"arguments\": {\"sql\": \"SELECT count(*) FROM orders\"}}\n```\nDone.";
        let JsonDecision::Call(c) = parse_decision(reply, &tools(), "c1").unwrap() else {
            panic!("expected a call");
        };
        assert_eq!(c.name, "run_sql");
        assert_eq!(c.arguments["sql"], "SELECT count(*) FROM orders");
    }

    #[test]
    fn braces_inside_a_string_do_not_end_the_object() {
        let reply = r#"{"tool":"run_sql","arguments":{"sql":"SELECT '{\"a\":1}'::json"}}"#;
        let JsonDecision::Call(c) = parse_decision(reply, &tools(), "c1").unwrap() else {
            panic!("expected a call");
        };
        assert!(c.arguments["sql"].as_str().unwrap().contains("{\"a\":1}"));
    }

    #[test]
    fn an_answer_is_recognised() {
        let d = parse_decision(r#"{"answer": "There are 42 orders."}"#, &tools(), "c").unwrap();
        assert_eq!(d, JsonDecision::Answer("There are 42 orders.".into()));
    }

    #[test]
    fn alternative_key_spellings_are_accepted() {
        for body in [
            r#"{"tool_name":"run_sql","args":{"sql":"SELECT 1"}}"#,
            r#"{"name":"run_sql","input":{"sql":"SELECT 1"}}"#,
            r#"{"tool":"run_sql","parameters":{"sql":"SELECT 1"}}"#,
        ] {
            let JsonDecision::Call(c) = parse_decision(body, &tools(), "c").unwrap() else {
                panic!("expected a call for {body}");
            };
            assert_eq!(c.arguments["sql"], "SELECT 1");
        }
    }

    #[test]
    fn an_invented_tool_name_is_reported_with_the_real_list() {
        let err =
            parse_decision(r#"{"tool":"drop_table","arguments":{}}"#, &tools(), "c").unwrap_err();
        assert_eq!(err.code, ErrorCode::ToolNotFound);
        assert!(err.detail.unwrap().contains("run_sql"));
    }

    #[test]
    fn prose_with_no_json_is_an_error_not_a_silent_empty_call() {
        let err = parse_decision(
            "I think you should look at the orders table.",
            &tools(),
            "c",
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ProviderBadResponse);
    }

    #[test]
    fn the_prompt_lists_every_tool_and_both_reply_shapes() {
        let p = describe_tools(&tools());
        assert!(p.contains("run_sql"));
        assert!(p.contains("\"answer\""));
        assert!(p.contains("arguments schema"));
    }
}
