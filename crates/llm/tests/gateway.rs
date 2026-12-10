//! Gateway behaviour against a real HTTP server.
//!
//! These go through `reqwest`, the SSE framing and both protocol adapters, so
//! they catch the plumbing bugs a stubbed trait would hide.

use std::sync::Arc;

use quarry_core::llm::{ChatRequest, FinishReason, StreamEvent, ToolChoice};
use quarry_core::{Config, ErrorCode, Message, ToolDecl};
use quarry_llm::Gateway;
use quarry_llm::mock::{MockModelServer, MockReply};
use quarry_llm::retry::RetryPolicy;
use serde_json::json;

fn config_for(models: serde_json::Value, routing: serde_json::Value) -> Arc<Config> {
    let yaml = serde_json::to_string(&json!({
        "models": models,
        "routing": routing,
        "cache": {"enabled": false}
    }))
    .unwrap();
    // YAML is a superset of JSON, so the normal loader path is exercised.
    Arc::new(Config::from_yaml(&yaml).expect("config"))
}

async fn openai_gateway(mock: &MockModelServer) -> Gateway {
    let cfg = config_for(
        json!([{ "name": "fast", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock" }]),
        json!({ "default": "fast" }),
    );
    Gateway::new(cfg).expect("gateway")
}

async fn anthropic_gateway(mock: &MockModelServer) -> Gateway {
    let cfg = config_for(
        json!([{ "name": "smart", "protocol": "anthropic",
                 "base_url": mock.anthropic_base_url(), "model": "mock" }]),
        json!({ "default": "smart" }),
    );
    Gateway::new(cfg).expect("gateway")
}

fn sql_tool() -> ToolDecl {
    ToolDecl {
        name: "run_sql".into(),
        description: "Run one read-only SELECT".into(),
        input_schema: json!({"type":"object","properties":{"sql":{"type":"string"}},
                             "required":["sql"]}),
    }
}

#[tokio::test]
async fn both_protocols_answer_the_same_question_identically() {
    let mock = MockModelServer::start().await;

    for (label, gw) in [
        ("openai", openai_gateway(&mock).await),
        ("anthropic", anthropic_gateway(&mock).await),
    ] {
        mock.reset();
        mock.script("orders", MockReply::text("There were 42 orders."));
        let model = if label == "openai" { "fast" } else { "smart" };
        let resp = gw
            .complete_with_cost(ChatRequest::new(
                model,
                vec![Message::user("how many orders?")],
            ))
            .await
            .expect(label)
            .0;
        assert_eq!(resp.text, "There were 42 orders.", "{label}");
        assert_eq!(resp.finish_reason, FinishReason::Stop, "{label}");
        assert_eq!(resp.usage.tokens_in, 20, "{label}");
    }
}

#[tokio::test]
async fn a_tool_call_survives_both_protocols_whole() {
    let mock = MockModelServer::start().await;

    for (label, gw, model) in [
        ("openai", openai_gateway(&mock).await, "fast"),
        ("anthropic", anthropic_gateway(&mock).await, "smart"),
    ] {
        mock.reset();
        mock.script(
            "revenue",
            MockReply::tool("run_sql", json!({"sql": "SELECT sum(total) FROM orders"})),
        );
        let req = ChatRequest::new(model, vec![Message::user("what is revenue?")])
            .tools(vec![sql_tool()]);
        let (resp, cost) = gw.complete_with_cost(req).await.expect(label);
        assert_eq!(resp.finish_reason, FinishReason::ToolUse, "{label}");
        assert_eq!(resp.tool_calls.len(), 1, "{label}");
        assert_eq!(resp.tool_calls[0].name, "run_sql", "{label}");
        assert_eq!(
            resp.tool_calls[0].arguments["sql"], "SELECT sum(total) FROM orders",
            "{label}"
        );
        assert!(!cost.from_cache, "{label}");
    }
}

#[tokio::test]
async fn streaming_reassembles_text_and_reports_usage_at_the_end() {
    let mock = MockModelServer::start().await;
    let gw = openai_gateway(&mock).await;
    mock.script(
        "revenue",
        MockReply::text("Doanh thu tháng 1 là 1.200.000 đồng."),
    );

    let mut deltas = Vec::new();
    let mut done = None;
    let mut stream = gw
        .stream_events(ChatRequest::new("fast", vec![Message::user("revenue?")]))
        .await
        .expect("stream");
    use futures::StreamExt;
    while let Some(ev) = stream.next().await {
        match ev.expect("event") {
            StreamEvent::Delta { text } => deltas.push(text),
            StreamEvent::Done {
                finish_reason,
                usage,
            } => done = Some((finish_reason, usage)),
            _ => {}
        }
    }
    // Multi-byte Vietnamese text must survive being chunked and reassembled.
    assert_eq!(deltas.concat(), "Doanh thu tháng 1 là 1.200.000 đồng.");
    assert!(
        deltas.len() > 1,
        "the mock streams in chunks; this asserts reassembly"
    );
    let (finish, usage) = done.expect("stream must end with Done");
    assert_eq!(finish, FinishReason::Stop);
    assert_eq!(usage.tokens_out, 8);
}

#[tokio::test]
async fn a_streamed_tool_call_arrives_once_and_parsed() {
    let mock = MockModelServer::start().await;
    mock.script(
        "top",
        MockReply::tool("run_sql", json!({"sql": "SELECT * FROM p LIMIT 5"})),
    );

    for (label, gw, model) in [
        ("openai", openai_gateway(&mock).await, "fast"),
        ("anthropic", anthropic_gateway(&mock).await, "smart"),
    ] {
        mock.reset();
        mock.script(
            "top",
            MockReply::tool("run_sql", json!({"sql": "SELECT * FROM p LIMIT 5"})),
        );
        let req =
            ChatRequest::new(model, vec![Message::user("top products")]).tools(vec![sql_tool()]);
        let resp = gw.collect_stream(req).await.expect(label);
        assert_eq!(resp.tool_calls.len(), 1, "{label}");
        assert_eq!(
            resp.tool_calls[0].arguments["sql"], "SELECT * FROM p LIMIT 5",
            "{label}"
        );
        assert_eq!(resp.finish_reason, FinishReason::ToolUse, "{label}");
    }
}

#[tokio::test]
async fn a_rate_limit_is_retried_then_succeeds() {
    let mock = MockModelServer::start().await;
    let gw = openai_gateway(&mock).await.with_retry_policy(RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1,
        max_delay_ms: 2,
    });

    // Scripts are consumed in order, so this is: fail, fail, succeed.
    mock.script(
        "orders",
        MockReply::Error {
            status: 429,
            body: "slow down".into(),
        },
    );
    mock.script(
        "orders",
        MockReply::Error {
            status: 503,
            body: "overloaded".into(),
        },
    );
    mock.script("orders", MockReply::text("42"));

    let resp = gw
        .complete_with_cost(ChatRequest::new("fast", vec![Message::user("orders?")]))
        .await
        .expect("should recover")
        .0;
    assert_eq!(resp.text, "42");
    assert_eq!(mock.requests().len(), 3, "two retries then success");
}

#[tokio::test]
async fn a_bad_key_is_not_retried() {
    let mock = MockModelServer::start().await;
    let gw = openai_gateway(&mock).await.with_retry_policy(RetryPolicy {
        max_attempts: 5,
        base_delay_ms: 1,
        max_delay_ms: 2,
    });
    mock.script_any(MockReply::Error {
        status: 401,
        body: "bad key".into(),
    });

    let err = gw
        .complete_with_cost(ChatRequest::new("fast", vec![Message::user("q")]))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::MissingApiKey);
    assert_eq!(
        mock.requests().len(),
        1,
        "a permanent failure must not be retried"
    );
}

#[tokio::test]
async fn the_cache_serves_the_second_identical_question_for_free() {
    let mock = MockModelServer::start().await;
    let cfg = config_for(
        json!([{ "name": "fast", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock",
                 "price_in_per_mtok": 3.0, "price_out_per_mtok": 15.0 }]),
        json!({ "default": "fast" }),
    );
    // Re-enable the cache for this one test.
    let mut cfg = (*cfg).clone();
    cfg.cache.enabled = true;
    let gw = Gateway::new(Arc::new(cfg)).expect("gateway");

    mock.script("orders", MockReply::text("42"));
    let req = ChatRequest::new("fast", vec![Message::user("how many orders?")]);

    let (first, cost1) = gw.complete_with_cost(req.clone()).await.expect("first");
    assert!(!first.from_cache);
    assert!(cost1.cost_usd > 0.0, "a real call costs money");

    let (second, cost2) = gw.complete_with_cost(req).await.expect("second");
    assert_eq!(second.text, "42");
    assert!(second.from_cache);
    assert_eq!(cost2.cost_usd, 0.0, "a cache hit must not be billed");
    assert_eq!(cost2.usage.tokens_in, 0, "nor counted as tokens spent");
    assert_eq!(mock.requests().len(), 1, "the provider was called once");
}

#[tokio::test]
async fn a_model_without_native_tools_gets_them_in_the_prompt() {
    let mock = MockModelServer::start().await;
    let cfg = config_for(
        json!([{ "name": "local", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock",
                 "tool_support": "json_prompt" }]),
        json!({ "default": "local" }),
    );
    let gw = Gateway::new(cfg).expect("gateway");

    // The model replies in prose with a JSON object, as such models do.
    mock.script(
        "orders",
        MockReply::text(
            "I'll query that.\n```json\n{\"tool\": \"run_sql\", \
             \"arguments\": {\"sql\": \"SELECT count(*) FROM orders\"}}\n```",
        ),
    );
    let req =
        ChatRequest::new("local", vec![Message::user("how many orders?")]).tools(vec![sql_tool()]);
    let resp = gw.complete_with_cost(req).await.expect("fallback").0;

    assert_eq!(resp.finish_reason, FinishReason::ToolUse);
    assert_eq!(resp.tool_calls[0].name, "run_sql");
    assert_eq!(
        resp.tool_calls[0].arguments["sql"],
        "SELECT count(*) FROM orders"
    );

    let sent = mock.last_request().expect("a request was made");
    assert!(
        sent.get("tools").is_none(),
        "no `tools` field goes to such a server"
    );
    let system = sent["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(
        system.contains("run_sql"),
        "the tool list is described in the prompt instead"
    );
    assert!(system.contains("\"answer\""));
}

#[tokio::test]
async fn the_prompt_fallback_describes_tools_exactly_once_when_streaming() {
    let mock = MockModelServer::start().await;
    let cfg = config_for(
        json!([{ "name": "local", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock",
                 "tool_support": "json_prompt" }]),
        json!({ "default": "local" }),
    );
    let gw = Gateway::new(cfg).expect("gateway");
    mock.script_any(MockReply::text(r#"{"answer": "There are 42."}"#));

    let req = ChatRequest::new("local", vec![Message::user("orders?")]).tools(vec![sql_tool()]);
    let resp = gw.collect_stream(req).await.expect("stream");
    assert_eq!(resp.text, "There are 42.");

    let system = mock.last_request().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        system.matches("Available tools:").count(),
        1,
        "the tool block must not be injected twice on the streaming path"
    );
}

#[tokio::test]
async fn offline_mode_refuses_an_off_host_model() {
    // The config validator already rejects this combination at load, which is
    // the real guard; this covers a config mutated after load.
    let mock = MockModelServer::start().await;
    let mut cfg = (*config_for(
        json!([{ "name": "cloudish", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock" }]),
        json!({ "default": "cloudish" }),
    ))
    .clone();
    cfg.models[0].base_url = "https://api.example.com/v1".into();
    cfg.guardrails.offline_only = true;
    let gw = Gateway::new(Arc::new(cfg)).expect("gateway");

    let err = gw
        .complete_with_cost(ChatRequest::new("cloudish", vec![Message::user("q")]))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    assert_eq!(mock.requests().len(), 0, "no request may leave the host");
}

#[tokio::test]
async fn a_missing_api_key_fails_before_any_request() {
    let mock = MockModelServer::start().await;
    let cfg = config_for(
        json!([{ "name": "cloud", "protocol": "anthropic",
                 "base_url": mock.anthropic_base_url(), "model": "mock",
                 "api_key_env": "QUARRY_TEST_KEY_THAT_IS_NOT_SET" }]),
        json!({ "default": "cloud" }),
    );
    let gw = Gateway::new(cfg).expect("gateway");
    let err = gw
        .complete_with_cost(ChatRequest::new("cloud", vec![Message::user("q")]))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::MissingApiKey);
    assert_eq!(mock.requests().len(), 0);
}

#[tokio::test]
async fn pii_is_masked_on_the_way_out_but_sql_arguments_are_not() {
    let mock = MockModelServer::start().await;
    let mut cfg = (*config_for(
        json!([{ "name": "fast", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock" }]),
        json!({ "default": "fast" }),
    ))
    .clone();
    cfg.guardrails.mask_pii = true;
    let gw = Gateway::new(Arc::new(cfg)).expect("gateway");
    mock.script_any(MockReply::text("ok"));

    let req = ChatRequest::new(
        "fast",
        vec![
            Message::user("find the order for an.nguyen@example.com"),
            Message::assistant_calls(
                None,
                vec![quarry_core::ToolCall {
                    id: "c1".into(),
                    name: "run_sql".into(),
                    arguments: json!({"sql": "SELECT * FROM c WHERE email='an.nguyen@example.com'"}),
                }],
            ),
        ],
    );
    gw.complete_with_cost(req).await.expect("call");

    let sent = mock.last_request().unwrap();
    let user = sent["messages"][0]["content"].as_str().unwrap();
    assert!(user.contains("[email]"), "user text is masked");
    assert!(!user.contains("an.nguyen@example.com"));

    // Rewriting the assistant's own SQL would corrupt a query that was already
    // authorised against the real schema.
    let args = sent["messages"][1]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert!(
        args.contains("an.nguyen@example.com"),
        "tool arguments must not be rewritten"
    );
}

#[tokio::test]
async fn an_unscripted_question_fails_loudly() {
    // A mock that answered anything by default would let a test pass while
    // asking a question nobody wrote an expectation for.
    let mock = MockModelServer::start().await;
    let gw = openai_gateway(&mock)
        .await
        .with_retry_policy(RetryPolicy::none());
    let err = gw
        .complete_with_cost(ChatRequest::new(
            "fast",
            vec![Message::user("nothing scripted")],
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProviderBadResponse);
    assert!(
        err.detail.unwrap().contains("no script for"),
        "the failure names the unscripted question"
    );
}

#[tokio::test]
async fn embeddings_come_back_normalised_and_deterministic() {
    let mock = MockModelServer::start().await;
    let cfg = config_for(
        json!([{ "name": "embed", "protocol": "openai",
                 "base_url": mock.openai_base_url(), "model": "mock-embed" }]),
        json!({ "default": "embed", "embeddings": "embed" }),
    );
    let gw = Gateway::new(cfg).expect("gateway");

    let texts = vec!["orders table".to_string(), "customers table".to_string()];
    let a = gw.embed_with("embed", &texts).await.expect("embed");
    let b = gw.embed_with("embed", &texts).await.expect("embed again");
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].len(), 384);
    assert_eq!(a, b, "the mock embedder must be deterministic for CI");

    let norm: f32 = a[0].iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!(
        (norm - 1.0).abs() < 1e-3,
        "vectors are L2-normalised, got {norm}"
    );
    assert_ne!(a[0], a[1], "different text must give different vectors");
}

#[tokio::test]
async fn required_tool_choice_is_sent_in_each_protocol_dialect() {
    let mock = MockModelServer::start().await;

    let mut req = ChatRequest::new("fast", vec![Message::user("q")]).tools(vec![sql_tool()]);
    req.tool_choice = ToolChoice::Required;
    mock.script_any(MockReply::tool("run_sql", json!({"sql": "SELECT 1"})));
    openai_gateway(&mock)
        .await
        .complete_with_cost(req)
        .await
        .expect("openai");
    assert_eq!(mock.last_request().unwrap()["tool_choice"], "required");

    mock.reset();
    let mut req = ChatRequest::new("smart", vec![Message::user("q")]).tools(vec![sql_tool()]);
    req.tool_choice = ToolChoice::Required;
    mock.script_any(MockReply::tool("run_sql", json!({"sql": "SELECT 1"})));
    anthropic_gateway(&mock)
        .await
        .complete_with_cost(req)
        .await
        .expect("anthropic");
    assert_eq!(mock.last_request().unwrap()["tool_choice"]["type"], "any");
}
