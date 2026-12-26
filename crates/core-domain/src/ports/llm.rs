use async_trait::async_trait;
use std::sync::Arc;

use crate::domain::value_objects::{Message, ProviderId, TokenUsage, ToolCall, ToolSpec};

pub type TextDeltaSink = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct AgentResponse {
    pub content: String,
    pub usage: TokenUsage,
    /// Tool-call requests from the model (empty for a plain text turn).
    pub tool_calls: Vec<ToolCall>,
    /// See [`Message::reasoning`].
    pub reasoning: Option<String>,
}

impl AgentResponse {
    pub fn text(content: impl Into<String>, usage: TokenUsage) -> Self {
        Self {
            content: content.into(),
            usage,
            tool_calls: vec![],
            reasoning: None,
        }
    }
}

#[derive(Debug)]
pub enum LlmError {
    Request(String),
    /// Non-success HTTP status from the provider, kept typed so retry logic
    /// can decide by status instead of substring-matching free text.
    Http {
        status: u16,
    },
    Auth {
        provider: ProviderId,
    },
    RateLimited {
        retry_after: Option<u64>,
    },
    Timeout,
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(msg) => write!(f, "request error: {msg}"),
            Self::Http { status } => write!(f, "provider returned HTTP {status}"),
            Self::Auth { provider } => write!(
                f,
                "authentication failed for {}; check API key",
                provider.as_str()
            ),
            Self::RateLimited { retry_after } => match retry_after {
                Some(secs) => write!(f, "rate limited; retry after {secs}s"),
                None => write!(f, "rate limited"),
            },
            Self::Timeout => write!(f, "request timed out"),
        }
    }
}

impl std::error::Error for LlmError {}

/// Driven port (hexagonal): infrastructure implements this with a concrete
/// LLM provider HTTP client. Domain and application depend on this trait only.
#[async_trait]
pub trait LlmPort: Send + Sync {
    /// Generate one assistant turn from a chat transcript, offering the model
    /// the given tools to call. Implementations may populate
    /// [`AgentResponse::tool_calls`] when the model requests tool use.
    async fn generate(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
    ) -> Result<AgentResponse, LlmError>;

    /// Generate one turn while forwarding text as it arrives. Providers without
    /// a streaming implementation retain compatibility via this final-chunk default.
    async fn generate_stream(
        &self,
        provider: &ProviderId,
        model_id: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        temperature: Option<f64>,
        on_delta: TextDeltaSink,
    ) -> Result<AgentResponse, LlmError> {
        let response = self
            .generate(provider, model_id, messages, tools, temperature)
            .await?;
        if !response.content.is_empty() {
            on_delta(response.content.clone());
        }
        Ok(response)
    }

    /// Models the account can use, as (id, name). Empty when the provider
    /// cannot list them.
    async fn models(&self) -> Result<Vec<(String, String)>, LlmError> {
        Ok(Vec::new())
    }

    /// How many tokens the model takes, where only the server can tell, as
    /// with one that runs on this computer. May load the model.
    async fn context_window(&self, _model_id: &str) -> Option<u64> {
        None
    }
}
