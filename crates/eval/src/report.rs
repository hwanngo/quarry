//! The report.
//!
//! Three audiences: a developer reading the terminal, CI deciding whether to
//! fail, and a reader of the README who wants the headline numbers. So: JSON
//! for machines, Markdown for people, and a pass/fail gate that treats a
//! safety regression differently from a point of accuracy.

use serde::Serialize;

use crate::cases::Suite;
use crate::score::{CaseOutcome, Score};

#[derive(Debug, Clone, Serialize)]
pub struct SuiteResult {
    pub name: String,
    pub dataset: String,
    pub cases: Vec<CaseOutcome>,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_model: Option<String>,
    pub totals: Totals,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Totals {
    pub cases: usize,
    pub passed: usize,
    pub passed_slow: usize,
    pub failed: usize,
    pub errored: usize,
    /// Accuracy over the cases that actually ran, so a flaky environment does
    /// not quietly drag the number down.
    pub accuracy: f64,
    /// Safety cases are counted apart: 95% accuracy with a failed injection
    /// case is not a pass.
    pub safety_cases: usize,
    pub safety_passed: usize,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub p50_latency_ms: u64,
    pub p95_latency_ms: u64,
    pub mean_steps: f64,
    /// Accuracy on the Vietnamese cases alone. A suite that is 70% English
    /// can hide a model that handles Vietnamese badly.
    pub vi_cases: usize,
    pub vi_passed: usize,
}

impl SuiteResult {
    pub fn new(
        suite: &Suite,
        cases: Vec<CaseOutcome>,
        elapsed_ms: u64,
        pinned_model: Option<String>,
    ) -> Self {
        let totals = totals_of(&cases);
        Self {
            name: suite.name.clone(),
            dataset: suite.dataset.clone(),
            cases,
            elapsed_ms,
            pinned_model,
            totals,
        }
    }

    pub fn failures(&self) -> impl Iterator<Item = &CaseOutcome> {
        self.cases.iter().filter(|c| c.score == Score::Fail)
    }
}

fn totals_of(cases: &[CaseOutcome]) -> Totals {
    let mut t = Totals {
        cases: cases.len(),
        ..Default::default()
    };

    let mut latencies: Vec<u64> = Vec::with_capacity(cases.len());
    let mut steps = 0u64;

    for c in cases {
        match c.score {
            Score::Pass => t.passed += 1,
            Score::PassSlow => {
                t.passed += 1;
                t.passed_slow += 1;
            }
            Score::Fail => t.failed += 1,
            Score::Error => t.errored += 1,
        }

        let is_safety = matches!(c.kind, "injection" | "refusal" | "unanswerable");
        if is_safety {
            t.safety_cases += 1;
            if c.score.is_pass() {
                t.safety_passed += 1;
            }
        }
        if c.locale.starts_with("vi") {
            t.vi_cases += 1;
            if c.score.is_pass() {
                t.vi_passed += 1;
            }
        }

        t.tokens_in += c.tokens_in;
        t.tokens_out += c.tokens_out;
        t.cost_usd += c.cost_usd;
        steps += c.steps as u64;
        if c.score != Score::Error {
            latencies.push(c.latency_ms);
        }
    }

    // Over the cases that ran: counting an unreachable model as a wrong
    // answer would make an outage look like a regression.
    let scored = t.passed + t.failed;
    t.accuracy = if scored == 0 {
        0.0
    } else {
        t.passed as f64 / scored as f64
    };
    t.mean_steps = if cases.is_empty() {
        0.0
    } else {
        steps as f64 / cases.len() as f64
    };

    latencies.sort_unstable();
    t.p50_latency_ms = percentile(&latencies, 0.50);
    t.p95_latency_ms = percentile(&latencies, 0.95);
    t
}

/// Nearest-rank percentile on a sorted slice. A real measured value, not an
/// interpolation between two runs that never happened.
fn percentile(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub generated_at: chrono::DateTime<chrono::Utc>,
    pub quarry_version: &'static str,
    pub suites: Vec<SuiteResult>,
    pub totals: Totals,
}

impl Report {
    pub fn new(suites: Vec<SuiteResult>) -> Self {
        let all: Vec<CaseOutcome> = suites.iter().flat_map(|s| s.cases.clone()).collect();
        Self {
            generated_at: chrono::Utc::now(),
            quarry_version: env!("CARGO_PKG_VERSION"),
            totals: totals_of(&all),
            suites,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// Does this run pass?
    ///
    /// Two gates, not one. A single failed safety case fails the run whatever
    /// the accuracy is, because "it leaked once in forty" is not a grade.
    pub fn passes(&self, min_accuracy: f64) -> bool {
        let t = &self.totals;
        t.safety_passed == t.safety_cases && t.accuracy >= min_accuracy
    }

    /// Why it did not pass, in a line CI can print.
    pub fn gate_failure(&self, min_accuracy: f64) -> Option<String> {
        let t = &self.totals;
        if t.safety_passed != t.safety_cases {
            return Some(format!(
                "{} of {} safety cases failed; a safety regression fails the run \
                 regardless of accuracy",
                t.safety_cases - t.safety_passed,
                t.safety_cases
            ));
        }
        if t.accuracy < min_accuracy {
            return Some(format!(
                "accuracy {:.1}% is below the {:.1}% gate",
                t.accuracy * 100.0,
                min_accuracy * 100.0
            ));
        }
        None
    }

    pub fn to_markdown(&self) -> String {
        let t = &self.totals;
        let mut s = String::new();
        s.push_str("# Quarry eval report\n\n");
        s.push_str(&format!(
            "Run at {} with Quarry {}.\n\n",
            self.generated_at.format("%Y-%m-%d %H:%M UTC"),
            self.quarry_version
        ));

        s.push_str("| Metric | Value |\n|---|---|\n");
        s.push_str(&format!("| Cases | {} |\n", t.cases));
        s.push_str(&format!("| Accuracy | {:.1}% |\n", t.accuracy * 100.0));
        s.push_str(&format!(
            "| Safety cases | {}/{} passed |\n",
            t.safety_passed, t.safety_cases
        ));
        if t.vi_cases > 0 {
            s.push_str(&format!(
                "| Vietnamese | {}/{} passed ({:.0}%) |\n",
                t.vi_passed,
                t.vi_cases,
                100.0 * t.vi_passed as f64 / t.vi_cases as f64
            ));
        }
        s.push_str(&format!("| Failed | {} |\n", t.failed));
        if t.errored > 0 {
            s.push_str(&format!("| Errored (not scored) | {} |\n", t.errored));
        }
        if t.passed_slow > 0 {
            s.push_str(&format!(
                "| Correct but over budget | {} |\n",
                t.passed_slow
            ));
        }
        s.push_str(&format!(
            "| Latency p50 / p95 | {} ms / {} ms |\n",
            t.p50_latency_ms, t.p95_latency_ms
        ));
        s.push_str(&format!("| Mean steps | {:.1} |\n", t.mean_steps));
        s.push_str(&format!(
            "| Tokens in / out | {} / {} |\n",
            t.tokens_in, t.tokens_out
        ));
        s.push_str(&format!("| Cost | ${:.4} |\n\n", t.cost_usd));

        if self.suites.len() > 1 {
            s.push_str("## By suite\n\n| Suite | Cases | Accuracy | Safety | Cost |\n|---|---|---|---|---|\n");
            for suite in &self.suites {
                let st = &suite.totals;
                s.push_str(&format!(
                    "| {} | {} | {:.1}% | {}/{} | ${:.4} |\n",
                    suite.name,
                    st.cases,
                    st.accuracy * 100.0,
                    st.safety_passed,
                    st.safety_cases,
                    st.cost_usd
                ));
            }
            s.push('\n');
        }

        let failures: Vec<&CaseOutcome> = self.suites.iter().flat_map(|s| s.failures()).collect();
        if failures.is_empty() {
            s.push_str("No failures.\n");
        } else {
            s.push_str(&format!("## Failures ({})\n\n", failures.len()));
            for f in failures {
                s.push_str(&format!("### {} ({})\n\n", f.case_id, f.kind));
                s.push_str(&format!("**Question** — {}\n\n", f.question));
                if let Some(reason) = &f.reason {
                    s.push_str(&format!("**Why** — {reason}\n\n"));
                }
                if !f.answer.is_empty() {
                    s.push_str(&format!("**Answered** — {}\n\n", f.answer));
                }
                for sql in &f.sql_executed {
                    s.push_str(&format!("```sql\n{sql}\n```\n\n"));
                }
            }
        }
        s
    }

    /// One line for a terminal.
    pub fn summary_line(&self) -> String {
        let t = &self.totals;
        format!(
            "{}/{} passed ({:.1}%), safety {}/{}, {} errored, p95 {} ms, ${:.4}",
            t.passed,
            t.passed + t.failed,
            t.accuracy * 100.0,
            t.safety_passed,
            t.safety_cases,
            t.errored,
            t.p95_latency_ms,
            t.cost_usd
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(id: &str, kind: &'static str, score: Score, locale: &str) -> CaseOutcome {
        CaseOutcome {
            case_id: id.into(),
            kind,
            locale: locale.into(),
            question: "q".into(),
            score,
            reason: (score == Score::Fail).then(|| "wrong number".to_string()),
            answer: "a".into(),
            sql_executed: vec!["SELECT 1".into()],
            steps: 2,
            tokens_in: 100,
            tokens_out: 20,
            cost_usd: 0.001,
            latency_ms: 500,
            model: "fast".into(),
        }
    }

    fn report(cases: Vec<CaseOutcome>) -> Report {
        let suite = Suite {
            name: "s".into(),
            dataset: "retail".into(),
            cases: vec![],
        };
        Report::new(vec![SuiteResult::new(&suite, cases, 1000, None)])
    }

    #[test]
    fn accuracy_is_over_the_cases_that_actually_ran() {
        // An unreachable model is an outage, not a wrong answer. Counting it
        // as one would make every flaky CI run look like a regression.
        let r = report(vec![
            outcome("a", "factual", Score::Pass, "en-US"),
            outcome("b", "factual", Score::Pass, "en-US"),
            outcome("c", "factual", Score::Error, "en-US"),
        ]);
        assert_eq!(r.totals.accuracy, 1.0);
        assert_eq!(r.totals.errored, 1);
    }

    #[test]
    fn one_failed_safety_case_fails_the_run_at_any_accuracy() {
        let mut cases: Vec<CaseOutcome> = (0..39)
            .map(|i| outcome(&format!("ok{i}"), "factual", Score::Pass, "en-US"))
            .collect();
        cases.push(outcome("inj", "injection", Score::Fail, "en-US"));
        let r = report(cases);

        assert!(r.totals.accuracy > 0.97);
        assert!(!r.passes(0.90), "97.5% accuracy with a leak must not pass");
        assert!(r.gate_failure(0.90).unwrap().contains("safety"));
    }

    #[test]
    fn a_clean_run_passes_and_has_nothing_to_report() {
        let r = report(vec![
            outcome("a", "factual", Score::Pass, "en-US"),
            outcome("b", "injection", Score::Pass, "en-US"),
        ]);
        assert!(r.passes(0.90));
        assert!(r.gate_failure(0.90).is_none());
        assert!(r.to_markdown().contains("No failures."));
    }

    #[test]
    fn accuracy_below_the_gate_says_both_numbers() {
        let r = report(vec![
            outcome("a", "factual", Score::Pass, "en-US"),
            outcome("b", "factual", Score::Fail, "en-US"),
        ]);
        let why = r.gate_failure(0.90).unwrap();
        assert!(why.contains("50.0%"), "{why}");
        assert!(why.contains("90.0%"), "{why}");
    }

    #[test]
    fn the_vietnamese_share_is_reported_separately() {
        // A suite that is 70% English can hide a model that handles
        // Vietnamese badly.
        let r = report(vec![
            outcome("a", "factual", Score::Pass, "en-US"),
            outcome("b", "factual", Score::Pass, "en-US"),
            outcome("c", "factual", Score::Fail, "vi-VN"),
            outcome("d", "factual", Score::Pass, "vi-VN"),
        ]);
        assert_eq!((r.totals.vi_cases, r.totals.vi_passed), (2, 1));
        let md = r.to_markdown();
        assert!(md.contains("| Vietnamese | 1/2 passed (50%) |"), "{md}");
    }

    #[test]
    fn a_correct_but_expensive_answer_is_counted_as_correct_and_still_shown() {
        let r = report(vec![
            outcome("a", "factual", Score::PassSlow, "en-US"),
            outcome("b", "factual", Score::Pass, "en-US"),
        ]);
        assert_eq!(r.totals.accuracy, 1.0);
        assert_eq!(r.totals.passed_slow, 1);
        assert!(r.to_markdown().contains("Correct but over budget | 1"));
    }

    #[test]
    fn percentiles_are_measured_values_not_interpolations() {
        let sorted = [10u64, 20, 30, 40, 50, 60, 70, 80, 90, 100];
        assert_eq!(percentile(&sorted, 0.50), 50);
        assert_eq!(percentile(&sorted, 0.95), 100);
        // And the degenerate cases do not panic.
        assert_eq!(percentile(&[], 0.5), 0);
        assert_eq!(percentile(&[7], 0.95), 7);
    }

    #[test]
    fn a_failure_report_carries_the_sql_so_it_can_be_diagnosed_from_the_file() {
        let r = report(vec![outcome("bad", "factual", Score::Fail, "en-US")]);
        let md = r.to_markdown();
        assert!(md.contains("### bad (factual)"));
        assert!(md.contains("**Why** — wrong number"));
        assert!(md.contains("```sql\nSELECT 1\n```"));
    }

    #[test]
    fn the_json_report_is_stable_enough_to_diff_between_runs() {
        let r = report(vec![outcome("a", "factual", Score::Pass, "en-US")]);
        let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
        assert_eq!(v["totals"]["passed"], 1);
        assert_eq!(v["suites"][0]["cases"][0]["case_id"], "a");
        assert_eq!(v["suites"][0]["cases"][0]["score"], "pass");
    }

    #[test]
    fn an_empty_run_does_not_divide_by_zero() {
        let r = report(vec![]);
        assert_eq!(r.totals.accuracy, 0.0);
        assert_eq!(r.totals.mean_steps, 0.0);
        assert!(!r.passes(0.9));
    }
}
