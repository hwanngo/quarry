//! The conversation shape Quarry uses internally. Both provider protocols
//! (OpenAI-compatible and Anthropic-compatible) are translated to and from
//! these types inside `quarry-llm`, so nothing above the gateway knows which
//! vendor answered.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// Carries one or more `ToolResult` blocks back to the model.
    Tool,
}

/// A request the model made to run one tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned id; echoed back on the matching result.
    pub id: String,
    pub name: String,
    /// Raw arguments. Validated against the tool's JSON schema before use —
    /// models do emit malformed objects, and a wrong type must not reach SQL.
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    /// The model's visible reasoning, when the provider exposes it.
    Thinking {
        text: String,
    },
    ToolUse(ToolCall),
    ToolResult(ToolResult),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self::text(Role::System, text)
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::text(Role::User, text)
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self::text(Role::Assistant, text)
    }

    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    pub fn tool_results(results: Vec<ToolResult>) -> Self {
        Self {
            role: Role::Tool,
            content: results.into_iter().map(ContentBlock::ToolResult).collect(),
        }
    }

    pub fn assistant_calls(text: Option<String>, calls: Vec<ToolCall>) -> Self {
        let mut content = Vec::with_capacity(calls.len() + 1);
        if let Some(t) = text.filter(|t| !t.is_empty()) {
            content.push(ContentBlock::Text { text: t });
        }
        content.extend(calls.into_iter().map(ContentBlock::ToolUse));
        Self {
            role: Role::Assistant,
            content,
        }
    }

    /// Visible text only — thinking blocks and tool plumbing are dropped.
    pub fn text_content(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse(c) => Some(c),
                _ => None,
            })
            .collect()
    }

    /// Rough character count, used for the context-window guard before a call.
    pub fn char_len(&self) -> usize {
        self.content
            .iter()
            .map(|b| match b {
                ContentBlock::Text { text } | ContentBlock::Thinking { text } => text.len(),
                ContentBlock::ToolUse(c) => c.name.len() + c.arguments.to_string().len(),
                ContentBlock::ToolResult(r) => r.content.len(),
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_can_speak_and_call_in_one_turn() {
        let m = Message::assistant_calls(
            Some("Checking the orders table.".into()),
            vec![ToolCall {
                id: "c1".into(),
                name: "run_sql".into(),
                arguments: serde_json::json!({"sql": "SELECT 1"}),
            }],
        );
        assert_eq!(m.text_content(), "Checking the orders table.");
        assert_eq!(m.tool_calls().len(), 1);
    }

    #[test]
    fn empty_preamble_is_not_stored_as_a_block() {
        let m = Message::assistant_calls(Some(String::new()), vec![]);
        assert!(m.content.is_empty());
    }
}
