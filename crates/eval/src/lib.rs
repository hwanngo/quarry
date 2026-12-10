//! The eval runner.
//!
//! An agent without an eval suite is a demo. This measures the same code the
//! product runs — the agent loop over the real connectors, driven through the
//! same `AgentEvent` stream — so a number here means something about what a
//! user would get.
//!
//! Scoring is by **result equivalence**, not string match on the SQL. Two
//! correct queries can look nothing alike, and a scorer that insists on one
//! spelling measures the author's taste rather than the agent's accuracy.

pub mod cases;
pub mod report;
pub mod runner;
pub mod score;

pub use cases::{Case, CaseKind, Expectation, Suite};
pub use report::{Report, SuiteResult};
pub use runner::{EvalConfig, Runner};
pub use score::{CaseOutcome, Score};
