//! Server-sent events.
//!
//! The agent's `AgentEvent` stream goes out unchanged: one named SSE event per
//! variant, with the variant's own JSON as data. The browser switches on the
//! event name, and the eval runner reads the same bytes, so there is no second
//! serialisation to keep in step.

use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use quarry_agent::AgentEvent;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

/// The SSE event name for a variant. Matching the serde tag exactly means the
/// frontend has one set of names to know, not two.
pub fn event_name(e: &AgentEvent) -> &'static str {
    match e {
        AgentEvent::Started { .. } => "started",
        AgentEvent::Retrieved { .. } => "retrieved",
        AgentEvent::Routed { .. } => "routed",
        AgentEvent::Delta { .. } => "delta",
        AgentEvent::Thinking { .. } => "thinking",
        AgentEvent::ToolStarted { .. } => "tool_started",
        AgentEvent::ToolFinished { .. } => "tool_finished",
        AgentEvent::ToolFailed { .. } => "tool_failed",
        AgentEvent::ApprovalRequired { .. } => "approval_required",
        AgentEvent::Finished(_) => "finished",
    }
}

/// Wrap an event channel as an SSE response.
pub fn stream(
    rx: mpsc::Receiver<AgentEvent>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let stream = ReceiverStream::new(rx).map(|e| {
        let name = event_name(&e);
        Ok(Event::default()
            .event(name)
            .json_data(&e)
            .unwrap_or_else(|_| Event::default().event(name).data("{}")))
    });

    // A keep-alive comment every 15s: a question against a cold local model
    // can be quiet for longer than a proxy's idle timeout, and the connection
    // dropping mid-answer looks like a crash to the user.
    Sse::new(stream).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_name_matches_its_serde_tag() {
        // The frontend switches on one string. Two spellings is a silently
        // ignored event.
        let samples = [
            AgentEvent::Delta { text: "x".into() },
            AgentEvent::Thinking { text: "x".into() },
            AgentEvent::Routed {
                model: "fast".into(),
                reason: "default".into(),
            },
            AgentEvent::Retrieved {
                tables: vec![],
                examples: 0,
                how: "lexical".into(),
            },
            AgentEvent::ToolStarted {
                seq: 1,
                tool: "run_sql".into(),
                input: serde_json::Value::Null,
            },
            AgentEvent::ToolFailed {
                seq: 1,
                tool: "run_sql".into(),
                code: quarry_core::ErrorCode::QueryFailed,
                params: Default::default(),
                detail: None,
            },
        ];
        for e in samples {
            let json = serde_json::to_value(&e).unwrap();
            assert_eq!(json["type"], event_name(&e), "{json}");
        }
    }
}
