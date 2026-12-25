//! Driven port (hexagonal): persistence of agent session transcripts so a
//! conversation can be resumed across restarts.

use serde::{Deserialize, Serialize};

use crate::domain::value_objects::{usage_cost, Message, TokenUsage};

/// Model, input tokens, output tokens, and cost in USD. The cost is missing
/// from older chats and from providers that do not report caching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnUsage(
    pub String,
    pub u64,
    pub u64,
    #[serde(default)] pub Option<f64>,
);

impl TurnUsage {
    pub fn cost_usd(&self) -> f64 {
        let Self(model, input, output, cost) = self;
        cost.unwrap_or_else(|| usage_cost(model, &TokenUsage::new(*input, *output)))
    }
}

/// A serializable record of one agent session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub created_at: String,
    pub transcript: Vec<Message>,
    /// One entry per completed turn, to price a session without replaying it.
    #[serde(default)]
    pub turn_usage: Vec<TurnUsage>,
    /// Name given by the user. Saving None keeps the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Folder the chat worked in. Unknown for older chats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// Driven port for storing/loading [`SessionRecord`]s on disk.
pub trait SessionStorePort: Send + Sync {
    /// Persist a session under its id.
    fn save(&self, session: &SessionRecord) -> Result<(), SessionStoreError>;
    /// Load a previously saved session by id.
    fn load(&self, id: &str) -> Option<SessionRecord>;
}

#[derive(Debug)]
pub enum SessionStoreError {
    Io(String),
}

impl std::fmt::Display for SessionStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(m) => write!(f, "session store io error : {m}"),
        }
    }
}
impl std::error::Error for SessionStoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_from_older_chats_still_loads() {
        let old: TurnUsage = serde_json::from_str(r#"["claude-sonnet-4-5",1000,1000]"#).unwrap();
        assert!((old.cost_usd() - 0.018).abs() < 1e-9);
        let new = TurnUsage("m".into(), 1, 2, Some(0.5));
        let text = serde_json::to_string(&new).unwrap();
        assert_eq!(serde_json::from_str::<TurnUsage>(&text).unwrap(), new);
        assert_eq!(new.cost_usd(), 0.5);
    }
}
