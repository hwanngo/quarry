//! The model gateway.
//!
//! One `Gateway` owns a connection pool and a cache and fronts every model in
//! config. Callers name a *logical* model (`fast`, `smart`); the gateway picks
//! the protocol, injects the key, retries transient failures, counts tokens
//! and cost, and normalises two very different wire formats into
//! `quarry_core::llm`.
//!
//! Writing this by hand rather than pulling in an SDK is deliberate: two
//! protocols cover every cloud vendor and every local server
//! (llama.cpp, Ollama, vLLM, LM Studio), and retry/stream/token accounting are
//! exactly the parts worth controlling.

pub mod cache;
pub mod gateway;
#[cfg(feature = "mock")]
pub mod mock;
pub mod protocol;
pub mod retry;
pub mod router;
pub mod tool_json;

pub use cache::{CacheKey, ResponseCache};
pub use gateway::Gateway;
pub use router::{Router, RoutingDecision};
