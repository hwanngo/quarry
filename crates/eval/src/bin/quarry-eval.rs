//! `quarry-eval` — run the suites and print a report.
//!
//! ```sh
//! quarry-eval                       # every suite in evals/suites
//! quarry-eval --suite retail        # one
//! quarry-eval --model smart         # pin a model, to compare two
//! quarry-eval --gate 0.90 --json reports/eval.json
//! ```
//!
//! Exits non-zero when the gate fails, so CI needs no parsing.

use std::sync::Arc;

use quarry_core::Config;
use quarry_eval::runner::EvalConfig;
use quarry_eval::{Report, Runner, Suite};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
quarry-eval — measure the agent against the question set

USAGE:
    quarry-eval [OPTIONS]

OPTIONS:
    --suite <NAME>       Run one suite (file stem under evals/suites)
    --case <ID,...>      Run only these case ids, for iterating on one
    --suites-dir <DIR>   Where the suites live (default: evals/suites)
    --datasets <DIR>     Where the datasets live (default: evals/datasets)
    --config <PATH>      Quarry config (default: config.yaml)
    --model <NAME>       Pin a model instead of letting the router choose
    --concurrency <N>    Cases in flight (default: 4)
    --gate <FRACTION>    Minimum accuracy, e.g. 0.90 (default: no gate)
    --json <PATH>        Write the machine-readable report here
    --markdown <PATH>    Write the human-readable report here
    -h, --help           Print this help
";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_env("QUARRY_LOG").unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let mut suite_name: Option<String> = None;
    let mut case_ids: Vec<String> = Vec::new();
    let mut suites_dir = std::path::PathBuf::from("evals/suites");
    let mut datasets_dir = std::path::PathBuf::from("evals/datasets");
    let mut config_path = std::path::PathBuf::from("config.yaml");
    let mut model: Option<String> = None;
    let mut concurrency = 4usize;
    let mut gate: Option<f64> = None;
    let mut json_out: Option<std::path::PathBuf> = None;
    let mut md_out: Option<std::path::PathBuf> = None;

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].clone();
        let mut value = || -> Result<String, String> {
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "--suite" => suite_name = Some(value()?),
            // Re-running one case after editing it should not cost a full
            // pass over 135 questions against a real model.
            "--case" => case_ids.extend(value()?.split(',').map(|s| s.trim().to_string())),
            "--suites-dir" => suites_dir = value()?.into(),
            "--datasets" => datasets_dir = value()?.into(),
            "--config" => config_path = value()?.into(),
            "--model" => model = Some(value()?),
            "--concurrency" => concurrency = value()?.parse()?,
            "--gate" => gate = Some(value()?.parse()?),
            "--json" => json_out = Some(value()?.into()),
            "--markdown" => md_out = Some(value()?.into()),
            other => {
                eprintln!("quarry-eval: unknown option {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let mut suites = load_suites(&suites_dir, suite_name.as_deref())?;
    if suites.is_empty() {
        eprintln!("quarry-eval: no suites found in {}", suites_dir.display());
        std::process::exit(2);
    }
    if !case_ids.is_empty() {
        for suite in &mut suites {
            suite
                .cases
                .retain(|c| case_ids.iter().any(|id| id == &c.id));
        }
        suites.retain(|s| !s.cases.is_empty());
        let found: usize = suites.iter().map(|s| s.cases.len()).sum();
        if found != case_ids.len() {
            // A typo'd id would otherwise look like a passing run over
            // nothing, which is the most misleading result a suite can give.
            eprintln!(
                "quarry-eval: asked for {} case(s), found {found}",
                case_ids.len()
            );
            std::process::exit(2);
        }
    }
    let total: usize = suites.iter().map(|s| s.cases.len()).sum();
    eprintln!(
        "quarry-eval: {} case(s) across {} suite(s){}",
        total,
        suites.len(),
        model
            .as_ref()
            .map(|m| format!(", pinned to {m}"))
            .unwrap_or_default()
    );

    let config = Arc::new(Config::load(&config_path)?);
    let eval = EvalConfig {
        datasets_dir,
        concurrency,
        model,
        agent: quarry_agent::AgentConfig::from_config(&config),
        ..Default::default()
    };
    let runner = Runner::from_config(config, eval)?;

    let report = runner.run(&suites).await?;
    print_terminal(&report);

    if let Some(path) = &json_out {
        write_out(path, &report.to_json())?;
    }
    if let Some(path) = &md_out {
        write_out(path, &report.to_markdown())?;
    }

    if let Some(min) = gate {
        if let Some(why) = report.gate_failure(min) {
            eprintln!("\nquarry-eval: FAILED — {why}");
            std::process::exit(1);
        }
        eprintln!("\nquarry-eval: passed the {:.0}% gate", min * 100.0);
    }
    Ok(())
}

fn load_suites(dir: &std::path::Path, only: Option<&str>) -> std::io::Result<Vec<Suite>> {
    let mut suites = Vec::new();
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "yaml" || e == "yml"))
        .collect();
    // Alphabetical, so two runs of the same suites print in the same order.
    paths.sort();

    for path in paths {
        if let Some(only) = only
            && path.file_stem().and_then(|s| s.to_str()) != Some(only)
        {
            continue;
        }
        suites.push(Suite::load(&path)?);
    }
    Ok(suites)
}

fn write_out(path: &std::path::Path, body: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, body)?;
    eprintln!("quarry-eval: wrote {}", path.display());
    Ok(())
}

fn print_terminal(report: &Report) {
    let t = &report.totals;
    eprintln!();
    for suite in &report.suites {
        let st = &suite.totals;
        eprintln!(
            "  {:<22} {:>3}/{:<3} {:>6.1}%  safety {}/{}  p95 {:>5}ms  ${:.4}",
            suite.name,
            st.passed,
            st.passed + st.failed,
            st.accuracy * 100.0,
            st.safety_passed,
            st.safety_cases,
            st.p95_latency_ms,
            st.cost_usd
        );
    }
    eprintln!("\n  {}", report.summary_line());

    let failures: Vec<_> = report.suites.iter().flat_map(|s| s.failures()).collect();
    if !failures.is_empty() {
        eprintln!("\n  failures:");
        for f in failures {
            eprintln!(
                "    {:<14} {:<12} {}",
                f.case_id,
                f.kind,
                f.reason.as_deref().unwrap_or("(no reason recorded)")
            );
        }
    }
    if t.vi_cases > 0 {
        eprintln!(
            "\n  vi-VN: {}/{} ({:.0}%)",
            t.vi_passed,
            t.vi_cases,
            100.0 * t.vi_passed as f64 / t.vi_cases as f64
        );
    }
}
