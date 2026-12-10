//! The agent.
//!
//! A hand-written state machine, not a framework. One question runs through
//! `retrieve → route → model → validate → tool → observe → repeat`, bounded by
//! a step count, a token budget and a wall clock, and every transition is
//! recorded as an `AgentEvent` so the same stream feeds the UI, the trace and
//! the eval runner.
//!
//! Three properties are deliberate and tested:
//!
//! * **data is never instruction** — tool output is wrapped so a cell
//!   containing "ignore previous instructions" is presented to the model as a
//!   value it read, not as something it was told
//! * **a failure is a chance to repair, twice** — a bad column name goes back
//!   to the model with the driver's message, but the same error three times
//!   ends the run instead of looping
//! * **a write never happens without a human** — a tool that changes anything
//!   outside Quarry parks as a pending action and the loop stops there

pub mod event;
pub mod loop_;
pub mod prompt;
pub mod registry;
pub mod tools;

pub use event::{AgentEvent, RunOutcome, StepRecord};
pub use loop_::{Agent, AgentConfig, RunRequest};
pub use registry::ToolRegistry;
