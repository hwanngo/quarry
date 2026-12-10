//! Provider-neutral request/response types. `quarry-llm` translates these to
//! and from each wire protocol; everything above the gateway speaks only this.

use serde::{Deserialize, Serialize};

use crate::message::{Message, ToolCall};

/// A tool as advertised to the model: name, prose description, JSON schema.
/// Generated from the Rust argument struct via `schemars`, so the schema can
/// never drift from the code that parses the arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDecl {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// Model decides whether to call a tool.
    Auto,
    /// Model must call some tool.
    Required,
    /// Model must answer in prose.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Logical model name from config (`fast`, `smart`), not a vendor id.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDecl>,
    #[serde(default = "d_choice")]
    pub tool_choice: ToolChoice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

fn d_choice() -> ToolChoice {
    ToolChoice::Auto
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            system: None,
            messages,
            tools: vec![],
            tool_choice: ToolChoice::Auto,
            max_tokens: None,
            temperature: None,
        }
    }

    pub fn system(mut self, s: impl Into<String>) -> Self {
        self.system = Some(s.into());
        self
    }

    pub fn tools(mut self, tools: Vec<ToolDecl>) -> Self {
        self.tools = tools;
        self
    }

    pub fn temperature(mut self, t: f32) -> Self {
        self.temperature = Some(t);
        self
    }

    /// Rough token estimate, used before the call to refuse a request that
    /// cannot fit rather than pay for a 400 from the provider.
    pub fn estimated_tokens(&self) -> u64 {
        let chars: usize = self.system.as_ref().map_or(0, String::len)
            + self.messages.iter().map(Message::char_len).sum::<usize>()
            + self
                .tools
                .iter()
                .map(|t| t.description.len() + t.input_schema.to_string().len())
                .sum::<usize>();
        // ~3.5 chars per token averaged over English and Vietnamese text.
        (chars as f64 / 3.5).ceil() as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Model finished its answer.
    Stop,
    /// Model wants one or more tools run.
    ToolUse,
    /// Provider cut the output at max_tokens.
    Length,
    /// Provider refused.
    Refusal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// Prompt tokens the provider served from its own cache, when reported.
    #[serde(default)]
    pub cached_in: u64,
}

impl Usage {
    /// Tokens charged for this call. `cached_in` is already part of
    /// `tokens_in`, so it is not added again.
    pub fn total(&self) -> u64 {
        self.tokens_in + self.tokens_out
    }
}

impl std::ops::Add for Usage {
    type Output = Usage;
    fn add(self, rhs: Usage) -> Usage {
        Usage {
            tokens_in: self.tokens_in + rhs.tokens_in,
            tokens_out: self.tokens_out + rhs.tokens_out,
            cached_in: self.cached_in + rhs.cached_in,
        }
    }
}

impl std::iter::Sum for Usage {
    fn sum<I: Iterator<Item = Usage>>(iter: I) -> Usage {
        iter.fold(Usage::default(), |a, b| a + b)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: FinishReason,
    pub usage: Usage,
    /// Vendor model id that actually answered — useful when a gateway or
    /// llama-swap silently serves a different build than configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// True when the gateway answered from its own cache: the run then costs
    /// nothing and the cost dashboard must not double-count it.
    #[serde(default)]
    pub from_cache: bool,
}

/// Incremental output. The agent forwards these to the API as SSE so the UI
/// can render tokens as they arrive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// A chunk of visible answer text.
    Delta { text: String },
    /// A chunk of the model's reasoning, when exposed.
    ThinkingDelta { text: String },
    /// A tool call finished assembling. Emitted whole: a half-parsed argument
    /// object must never reach a tool.
    ToolCall(ToolCall),
    /// Terminal event, exactly once.
    Done {
        finish_reason: FinishReason,
        usage: Usage,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_adds_across_steps() {
        let total: Usage = vec![
            Usage {
                tokens_in: 100,
                tokens_out: 20,
                cached_in: 0,
            },
            Usage {
                tokens_in: 50,
                tokens_out: 10,
                cached_in: 40,
            },
        ]
        .into_iter()
        .sum();
        assert_eq!(total.tokens_in, 150);
        assert_eq!(total.cached_in, 40);
    }

    #[test]
    fn estimate_grows_with_the_tool_schemas_we_send() {
        let base = ChatRequest::new("fast", vec![Message::user("how many orders?")]);
        let with_tools = base.clone().tools(vec![ToolDecl {
            name: "run_sql".into(),
            description: "Run one read-only SELECT".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"sql":{"type":"string"}}}),
        }]);
        assert!(with_tools.estimated_tokens() > base.estimated_tokens());
    }
}
