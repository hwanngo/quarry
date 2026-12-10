//! Model routing.
//!
//! Cheap model by default, strong model when the question looks like it needs
//! several steps. The signals are deliberately boring and explainable — a
//! classifier call to decide which model to call would double latency and cost
//! on every question, which is the opposite of the point.

use quarry_core::config::RoutingConfig;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecision {
    /// Logical model name from config.
    pub model: String,
    /// Why — surfaced in traces and in the run detail panel.
    pub reason: RoutingReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingReason {
    Default,
    /// Retrieval returned enough tables that a JOIN is likely.
    ManyTables,
    /// A long question usually carries several constraints.
    LongQuestion,
    /// Question text asks for comparison, trend or explanation.
    AnalyticalPhrasing,
    /// A cheap attempt already failed; escalate rather than loop.
    Escalated,
    /// Caller pinned the model (eval runs comparing models do this).
    Pinned,
}

impl RoutingReason {
    /// A stable key, not a sentence. The frontend localises it, the same way
    /// it localises an error code — so en-US and vi-VN cannot drift.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::ManyTables => "many_tables",
            Self::LongQuestion => "long_question",
            Self::AnalyticalPhrasing => "analytical_phrasing",
            Self::Escalated => "escalated",
            Self::Pinned => "pinned",
        }
    }
}

/// Phrases that in practice mean multi-step work. Both languages, because 30%
/// of the eval set is Vietnamese.
const ANALYTICAL: &[&str] = &[
    "compare",
    "versus",
    " vs ",
    "trend",
    "why",
    "explain",
    "year over year",
    "month over month",
    "growth",
    "breakdown",
    "correlat",
    "forecast",
    "cohort",
    "so sánh",
    "xu hướng",
    "tại sao",
    "vì sao",
    "giải thích",
    "tăng trưởng",
    "cùng kỳ",
    "phân tích",
    "dự báo",
    "tỷ lệ",
];

#[derive(Debug, Clone)]
pub struct Router {
    cfg: RoutingConfig,
}

impl Router {
    pub fn new(cfg: RoutingConfig) -> Self {
        Self { cfg }
    }

    pub fn embeddings_model(&self) -> Option<&str> {
        self.cfg.embeddings.as_deref()
    }

    /// Choose a model for a question.
    ///
    /// `candidate_tables` is what retrieval found. When there is no strong
    /// model configured — the pure-local setup — every question goes to the
    /// default, and the reason says `Default` rather than pretending to escalate.
    pub fn route(&self, question: &str, candidate_tables: usize) -> RoutingDecision {
        let Some(hard) = self.cfg.hard_questions.as_deref() else {
            return RoutingDecision {
                model: self.cfg.default.clone(),
                reason: RoutingReason::Default,
            };
        };

        if candidate_tables > self.cfg.escalate_above_tables {
            return RoutingDecision {
                model: hard.into(),
                reason: RoutingReason::ManyTables,
            };
        }
        if question.chars().count() > self.cfg.escalate_above_chars {
            return RoutingDecision {
                model: hard.into(),
                reason: RoutingReason::LongQuestion,
            };
        }
        let lowered = question.to_lowercase();
        if ANALYTICAL.iter().any(|p| lowered.contains(p)) {
            return RoutingDecision {
                model: hard.into(),
                reason: RoutingReason::AnalyticalPhrasing,
            };
        }
        RoutingDecision {
            model: self.cfg.default.clone(),
            reason: RoutingReason::Default,
        }
    }

    /// After a failed attempt on the cheap model, move up once. Returns `None`
    /// when there is nowhere to go, so the agent reports the real failure
    /// instead of retrying the same model forever.
    pub fn escalate(&self, current: &str) -> Option<RoutingDecision> {
        let hard = self.cfg.hard_questions.as_deref()?;
        if hard == current {
            return None;
        }
        Some(RoutingDecision {
            model: hard.into(),
            reason: RoutingReason::Escalated,
        })
    }

    pub fn pinned(model: impl Into<String>) -> RoutingDecision {
        RoutingDecision {
            model: model.into(),
            reason: RoutingReason::Pinned,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_tier() -> Router {
        Router::new(RoutingConfig {
            default: "fast".into(),
            hard_questions: Some("smart".into()),
            embeddings: None,
            escalate_above_tables: 3,
            escalate_above_chars: 280,
        })
    }

    fn local_only() -> Router {
        Router::new(RoutingConfig {
            default: "local".into(),
            hard_questions: None,
            embeddings: None,
            escalate_above_tables: 3,
            escalate_above_chars: 280,
        })
    }

    #[test]
    fn a_simple_lookup_uses_the_cheap_model() {
        let d = two_tier().route("how many orders yesterday?", 1);
        assert_eq!(d.model, "fast");
        assert_eq!(d.reason, RoutingReason::Default);
    }

    #[test]
    fn a_join_shaped_question_escalates() {
        let d = two_tier().route("revenue by region and product", 5);
        assert_eq!(d.model, "smart");
        assert_eq!(d.reason, RoutingReason::ManyTables);
    }

    #[test]
    fn analytical_phrasing_escalates_in_english_and_vietnamese() {
        assert_eq!(
            two_tier().route("compare Q1 and Q2 revenue", 1).model,
            "smart"
        );
        assert_eq!(
            two_tier().route("so sánh doanh thu Q1 và Q2", 1).model,
            "smart"
        );
        assert_eq!(
            two_tier().route("tại sao doanh thu giảm?", 1).model,
            "smart"
        );
    }

    #[test]
    fn long_questions_escalate_by_character_count_not_bytes() {
        // Vietnamese text is multi-byte; counting bytes would escalate far too
        // eagerly and send every Vietnamese question to the expensive model.
        let vi = "doanh thu".repeat(12); // 108 chars, ~110 bytes
        assert_eq!(two_tier().route(&vi, 1).reason, RoutingReason::Default);
        let long = "a".repeat(400);
        assert_eq!(
            two_tier().route(&long, 1).reason,
            RoutingReason::LongQuestion
        );
    }

    #[test]
    fn a_local_only_setup_never_claims_to_escalate() {
        let r = local_only();
        let d = r.route("so sánh doanh thu Q1 và Q2 theo từng vùng", 9);
        assert_eq!(d.model, "local");
        assert_eq!(d.reason, RoutingReason::Default);
        assert!(r.escalate("local").is_none());
    }

    #[test]
    fn escalation_does_not_loop_on_the_strong_model() {
        let r = two_tier();
        assert_eq!(r.escalate("fast").unwrap().model, "smart");
        assert!(r.escalate("smart").is_none(), "nowhere left to go");
    }
}
