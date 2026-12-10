//! Smoke tests against a real local model server.
//!
//! `#[ignore]` by default: CI must stay deterministic and offline. Run them
//! when a server is up to confirm a build actually honours tool calling:
//!
//! ```text
//! QUARRY_LOCAL_BASE_URL=http://localhost:11435/v1 \
//! QUARRY_LOCAL_MODEL=<model-id> \
//!   cargo test -p quarry-llm --features mock --test local_model -- --ignored --nocapture
//! ```

use std::sync::Arc;

use quarry_core::llm::{ChatRequest, FinishReason};
use quarry_core::{Config, Message, ToolDecl};
use quarry_llm::Gateway;
use serde_json::json;

fn gateway() -> Option<(Gateway, String)> {
    let base_url = std::env::var("QUARRY_LOCAL_BASE_URL").ok()?;
    let model = std::env::var("QUARRY_LOCAL_MODEL").ok()?;
    let yaml = serde_json::to_string(&json!({
        "models": [{
            "name": "local", "protocol": "openai",
            "base_url": base_url, "model": model,
            "context_window": 65536, "max_output_tokens": 512, "timeout_s": 600
        }],
        "routing": {"default": "local"},
        "cache": {"enabled": false}
    }))
    .unwrap();
    let cfg = Arc::new(Config::from_yaml(&yaml).expect("config"));
    Some((Gateway::new(cfg).expect("gateway"), model))
}

const SYSTEM: &str = "You are a data analyst. Use the run_sql tool to answer \
                      questions about data. Reply with a tool call, not prose.";

fn sql_tool() -> ToolDecl {
    ToolDecl {
        name: "run_sql".into(),
        description: "Run one read-only SQL SELECT against the orders database. \
                      Tables: orders(id, customer_id, total, created_at)."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {"sql": {"type": "string", "description": "A single SELECT"}},
            "required": ["sql"]
        }),
    }
}

#[tokio::test]
#[ignore = "needs a local model server; set QUARRY_LOCAL_BASE_URL and QUARRY_LOCAL_MODEL"]
async fn the_local_server_answers_plain_prose() {
    let Some((gw, model)) = gateway() else {
        eprintln!("skipped: QUARRY_LOCAL_BASE_URL / QUARRY_LOCAL_MODEL not set");
        return;
    };
    let req = ChatRequest::new("local", vec![Message::user("Reply with exactly: PONG")])
        .system("Follow the instruction exactly.")
        .temperature(0.0);
    let (resp, cost) = gw.complete_with_cost(req).await.expect("local call");
    println!(
        "model={model} text={:?} tokens={}/{} latency={}ms",
        resp.text.trim(),
        resp.usage.tokens_in,
        resp.usage.tokens_out,
        cost.latency_ms
    );
    assert!(!resp.text.trim().is_empty(), "the server returned no text");
    assert!(
        resp.usage.tokens_out > 0,
        "usage must be reported for the cost dashboard"
    );
}

#[tokio::test]
#[ignore = "needs a local model server"]
async fn the_local_server_really_does_native_tool_calling() {
    let Some((gw, model)) = gateway() else {
        eprintln!("skipped: QUARRY_LOCAL_BASE_URL / QUARRY_LOCAL_MODEL not set");
        return;
    };
    let req = ChatRequest::new(
        "local",
        vec![Message::user("How many orders are there in total?")],
    )
    .system(SYSTEM)
    .tools(vec![sql_tool()])
    .temperature(0.0);
    let (resp, cost) = gw.complete_with_cost(req).await.expect("local tool call");
    println!(
        "model={model} finish={:?} calls={:?} latency={}ms",
        resp.finish_reason, resp.tool_calls, cost.latency_ms
    );
    assert_eq!(
        resp.finish_reason,
        FinishReason::ToolUse,
        "this build advertises function_calling; if this fails, set \
         tool_support: json_prompt for it in config"
    );
    assert_eq!(resp.tool_calls[0].name, "run_sql");
    let sql = resp.tool_calls[0].arguments["sql"]
        .as_str()
        .unwrap_or_default();
    assert!(sql.to_uppercase().contains("SELECT"), "got {sql:?}");
}

#[tokio::test]
#[ignore = "needs a local model server"]
async fn the_local_server_streams_and_the_decoder_keeps_up() {
    let Some((gw, _)) = gateway() else {
        eprintln!("skipped: QUARRY_LOCAL_BASE_URL / QUARRY_LOCAL_MODEL not set");
        return;
    };
    let req = ChatRequest::new(
        "local",
        vec![Message::user(
            "Count from 1 to 5, separated by spaces. Nothing else.",
        )],
    )
    .temperature(0.0);
    let resp = gw.collect_stream(req).await.expect("stream");
    println!("streamed: {:?} usage={:?}", resp.text.trim(), resp.usage);
    assert!(resp.text.contains('1') && resp.text.contains('5'));
}
