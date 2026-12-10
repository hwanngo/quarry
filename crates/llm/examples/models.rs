//! What is configured, and whether each one answers.
//!
//! Uses Quarry's own config loader rather than a YAML library of its own,
//! which has two benefits: running it validates `config.yaml` through the
//! same code the server does, so a config this accepts is a config that
//! will start — and there is no second parser to disagree with the first.

use std::time::Duration;

use quarry_core::{Config, Protocol};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.yaml".to_string());
    // `load` validates, so a bad `cli` block or an off-host model under
    // `offline_only` is reported here instead of at the first question.
    let config = Config::load(&path)?;

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;

    println!(
        "{:<14} {:<10} {:<34} ENDPOINT / COMMAND",
        "NAME", "PROTOCOL", "MODEL"
    );
    for m in &config.models {
        let (endpoint, state) = match m.protocol {
            Protocol::Cli => {
                let cli = m.cli.as_ref().expect("validated");
                let endpoint = match &cli.docker {
                    Some(d) => format!("{} in {}", cli.command, d.image),
                    None => format!("{} on this host", cli.command),
                };
                // A containerised command is the image's problem, not
                // PATH's, so only a host command is looked for.
                let state = if cli.docker.is_some() {
                    "image not checked".to_string()
                } else if which(&cli.command) {
                    "installed".to_string()
                } else {
                    "NOT ON PATH".to_string()
                };
                (endpoint, state)
            }
            _ => {
                let url = m.base_url.clone();
                let probe = format!("{}/models", url.trim_end_matches('/'));
                let state = match http.get(&probe).send().await {
                    Ok(r) if r.status().is_success() => "up".to_string(),
                    // A 404 on /models still means something answered:
                    // plenty of servers do not implement that path.
                    Ok(r) => format!("reachable (HTTP {})", r.status().as_u16()),
                    Err(e) if e.is_timeout() => "timed out".to_string(),
                    Err(_) => "unreachable".to_string(),
                };
                (url, state)
            }
        };
        println!(
            "{:<14} {:<10} {:<34} {endpoint}  [{state}]",
            m.name,
            format!("{:?}", m.protocol).to_lowercase(),
            m.model,
        );
    }

    println!();
    println!("default: {}", config.routing.default);
    if let Some(hard) = &config.routing.hard_questions {
        println!("hard questions: {hard}");
    }
    Ok(())
}

/// Is this program on PATH, or an existing path of its own?
fn which(command: &str) -> bool {
    if command.contains('/') {
        return std::path::Path::new(command).is_file();
    }
    std::env::var("PATH")
        .map(|path| {
            std::env::split_paths(&path).any(|dir| {
                let candidate = dir.join(command);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}
