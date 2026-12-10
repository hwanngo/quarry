//! SQL guardrails.
//!
//! Model-written SQL is parsed into an AST and judged on the AST, never on the
//! string. String matching is what gets bypassed: `DELETE` hidden in a comment,
//! `/*!*/` tricks, `SeLeCt` casing, a write buried in a CTE. Parsing is also
//! how we can rewrite — adding a `LIMIT` the model forgot is a tree edit.
//!
//! This is the first of two lines of defence. The second is a read-only
//! database role with `statement_timeout`, enforced by the connector. A bug
//! here must not be enough to write to a customer's database.

pub mod allowlist;
pub mod hook;
pub mod policy;
pub mod process;
pub mod validate;

pub use allowlist::Allowlist;
pub use policy::{Dialect, SqlPolicy};
pub use validate::{ValidatedSql, validate};
