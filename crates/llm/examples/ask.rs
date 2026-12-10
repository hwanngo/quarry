//! Ask one configured model a question, through the real gateway.
//!
//! This exists for the failure that wastes the most time with a
//! command-backed model: it answers in your shell and fails as a service,
//! because the gateway hands it a cleared environment. Running it here goes
//! through the same `resolve`, the same `prepare` and the same spawn, so
//! what happens here is what happens in production.
//!
//!     cargo run -p quarry-llm --example ask -- --model claude-cli "how many orders?"

use quarry_core::{ChatRequest, Config, Message, ToolChoice};
use quarry_llm::Gateway;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("QUARRY_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut model = None;
    let mut config_path = "config.yaml".to_string();
    let mut words: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model" | "-m" => model = args.next(),
            "--config" | "-c" => {
                config_path = args.next().ok_or("--config needs a path")?;
            }
            other => words.push(other.to_string()),
        }
    }

    let config = Config::load(&config_path)?;
    let model = model.unwrap_or_else(|| config.routing.default.clone());
    let question = if words.is_empty() {
        "Reply with exactly: PONG".to_string()
    } else {
        words.join(" ")
    };

    let gateway = Gateway::new(std::sync::Arc::new(config))?;
    let (reply, cost) = gateway
        .complete_with_cost(ChatRequest {
            model: model.clone(),
            system: None,
            messages: vec![Message::user(&question)],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: None,
            temperature: None,
        })
        .await?;

    println!("--- {model} ---");
    println!("{}", reply.text);
    println!(
        "\n{} in / {} out ({} cached) · ${:.6} · {} ms · {:?}",
        cost.usage.tokens_in,
        cost.usage.tokens_out,
        cost.usage.cached_in,
        cost.cost_usd,
        cost.latency_ms,
        reply.finish_reason,
    );
    if let Some(id) = &reply.model_id {
        println!("answered by {id}");
    }
    Ok(())
}
