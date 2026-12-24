use serde::{Deserialize, Serialize};

use super::tool_call::ToolCall;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// An image a message carries, kept as a file so that chats stay small.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageRef {
    pub path: String,
    /// Such as `image/png`.
    pub media_type: String,
}

/// A chat message that may carry an assistant's requested [`ToolCall`]s or a
/// [`Role::Tool`] result referencing a specific call id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Populated for [`Role::Assistant`] messages that request tool use.
    pub tool_calls: Vec<ToolCall>,
    /// Populated for [`Role::Tool`] messages linking back to a call id.
    pub tool_call_id: Option<String>,
    /// Images sent by the user or returned by a tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
    /// The model's own thinking behind this message, as JSON in its provider's
    /// format. Sent back unchanged, so that it keeps its train of thought.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: vec![],
            tool_call_id: None,
            images: vec![],
            reasoning: None,
        }
    }

    pub fn with_images(mut self, images: Vec<ImageRef>) -> Self {
        self.images = images;
        self
    }

    pub fn with_reasoning(mut self, reasoning: Option<String>) -> Self {
        self.reasoning = reasoning;
        self
    }

    /// Build an assistant message carrying one or more requested [`ToolCall`]s.
    pub fn assistant_with_tools(tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: String::new(),
            tool_calls,
            tool_call_id: None,
            images: vec![],
            reasoning: None,
        }
    }

    /// Build a [`Role::Tool`] result message for a given call id.
    pub fn tool_result(call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: output.into(),
            tool_calls: vec![],
            tool_call_id: Some(call_id.into()),
            images: vec![],
            reasoning: None,
        }
    }
}
