//! Prompt cache.
//!
//! The key covers everything that can change an answer: model, system prompt,
//! every message, the tool declarations and the sampling settings. Leaving the
//! tool list out would be the classic bug — the same question with a different
//! tool set is a different question.
//!
//! Temperature above zero makes a response non-reproducible, so those calls are
//! not cached at all; serving a cached sample would quietly destroy the
//! variation the caller asked for.

use std::time::{Duration, Instant};

use parking_lot::Mutex;
use quarry_core::llm::{ChatRequest, ChatResponse};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey(pub String);

impl CacheKey {
    pub fn of(req: &ChatRequest, vendor_model: &str) -> Self {
        let mut h = Sha256::new();
        h.update(b"quarry-cache-v1\0");
        h.update(vendor_model.as_bytes());
        h.update(b"\0");
        h.update(req.system.as_deref().unwrap_or("").as_bytes());
        h.update(b"\0");
        // Canonical JSON of the messages: field order is stable because the
        // types derive Serialize in declaration order.
        h.update(serde_json::to_vec(&req.messages).unwrap_or_default());
        h.update(b"\0");
        // Tool set is part of the question.
        h.update(serde_json::to_vec(&req.tools).unwrap_or_default());
        h.update(b"\0");
        h.update(serde_json::to_vec(&req.tool_choice).unwrap_or_default());
        h.update(format!("\0{:?}\0{:?}", req.max_tokens, req.temperature).as_bytes());
        Self(hex::encode(h.finalize()))
    }
}

#[derive(Debug)]
struct Entry {
    response: ChatResponse,
    inserted: Instant,
}

/// In-process LRU-ish cache. Deliberately not the Postgres `llm_cache` table:
/// that one is shared across replicas and survives restarts, this one saves the
/// round trip inside a single eval run. The gateway consults both.
#[derive(Debug)]
pub struct ResponseCache {
    inner: Mutex<std::collections::HashMap<CacheKey, Entry>>,
    ttl: Duration,
    capacity: usize,
    enabled: bool,
}

impl ResponseCache {
    pub fn new(enabled: bool, ttl: Duration, capacity: usize) -> Self {
        Self {
            inner: Mutex::new(std::collections::HashMap::new()),
            ttl,
            capacity,
            enabled,
        }
    }

    pub fn disabled() -> Self {
        Self::new(false, Duration::ZERO, 0)
    }

    /// `true` when this request may be served from, and written to, a cache.
    pub fn is_cacheable(req: &ChatRequest) -> bool {
        req.temperature.unwrap_or(0.0) <= f32::EPSILON
    }

    pub fn get(&self, key: &CacheKey) -> Option<ChatResponse> {
        if !self.enabled {
            return None;
        }
        let mut map = self.inner.lock();
        let entry = map.get(key)?;
        if entry.inserted.elapsed() > self.ttl {
            map.remove(key);
            return None;
        }
        let mut r = entry.response.clone();
        // The caller must be able to tell a cache hit from a fresh call, or
        // the cost dashboard double-counts tokens that were never spent.
        r.from_cache = true;
        Some(r)
    }

    pub fn put(&self, key: CacheKey, response: ChatResponse) {
        if !self.enabled {
            return;
        }
        let mut map = self.inner.lock();
        if map.len() >= self.capacity {
            // Drop the oldest rather than clearing: a full flush on a hot path
            // would cost a re-run of everything in flight.
            if let Some(oldest) = map
                .iter()
                .min_by_key(|(_, e)| e.inserted)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(
            key,
            Entry {
                response,
                inserted: Instant::now(),
            },
        );
    }

    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::llm::{FinishReason, Usage};
    use quarry_core::{Message, ToolDecl};

    fn response(text: &str) -> ChatResponse {
        ChatResponse {
            text: text.into(),
            tool_calls: vec![],
            finish_reason: FinishReason::Stop,
            usage: Usage {
                tokens_in: 10,
                tokens_out: 3,
                cached_in: 0,
            },
            model_id: None,
            from_cache: false,
        }
    }

    #[test]
    fn the_same_question_hits() {
        let c = ResponseCache::new(true, Duration::from_secs(60), 10);
        let req = ChatRequest::new("fast", vec![Message::user("how many orders?")]);
        let key = CacheKey::of(&req, "qwen");
        assert!(c.get(&key).is_none());
        c.put(key.clone(), response("42"));
        let hit = c.get(&key).unwrap();
        assert_eq!(hit.text, "42");
        assert!(
            hit.from_cache,
            "callers must be able to skip cost accounting"
        );
    }

    #[test]
    fn changing_the_tool_set_changes_the_key() {
        let base = ChatRequest::new("fast", vec![Message::user("q")]);
        let with_tool = base.clone().tools(vec![ToolDecl {
            name: "run_sql".into(),
            description: "d".into(),
            input_schema: serde_json::json!({"type": "object"}),
        }]);
        assert_ne!(
            CacheKey::of(&base, "m"),
            CacheKey::of(&with_tool, "m"),
            "same prompt with different tools is a different question"
        );
    }

    #[test]
    fn changing_the_vendor_model_changes_the_key() {
        let req = ChatRequest::new("fast", vec![Message::user("q")]);
        assert_ne!(CacheKey::of(&req, "qwen"), CacheKey::of(&req, "gemma"));
    }

    #[test]
    fn a_sampled_call_is_never_cached() {
        let req = ChatRequest::new("fast", vec![Message::user("q")]).temperature(0.8);
        assert!(!ResponseCache::is_cacheable(&req));
        assert!(ResponseCache::is_cacheable(&ChatRequest::new(
            "fast",
            vec![Message::user("q")]
        )));
    }

    #[test]
    fn entries_expire() {
        let c = ResponseCache::new(true, Duration::ZERO, 10);
        let req = ChatRequest::new("fast", vec![Message::user("q")]);
        let key = CacheKey::of(&req, "m");
        c.put(key.clone(), response("old"));
        std::thread::sleep(Duration::from_millis(2));
        assert!(c.get(&key).is_none());
    }

    #[test]
    fn capacity_evicts_the_oldest_not_everything() {
        let c = ResponseCache::new(true, Duration::from_secs(60), 2);
        for i in 0..3 {
            let req = ChatRequest::new("fast", vec![Message::user(format!("q{i}"))]);
            c.put(CacheKey::of(&req, "m"), response(&i.to_string()));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(c.len(), 2);
        let newest = ChatRequest::new("fast", vec![Message::user("q2")]);
        assert!(c.get(&CacheKey::of(&newest, "m")).is_some());
    }

    #[test]
    fn a_disabled_cache_never_serves() {
        let c = ResponseCache::disabled();
        let req = ChatRequest::new("fast", vec![Message::user("q")]);
        let key = CacheKey::of(&req, "m");
        c.put(key.clone(), response("x"));
        assert!(c.get(&key).is_none());
    }
}
