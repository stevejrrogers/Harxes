//! Driven port: external tool providers (e.g. MCP servers) whose tools are
//! merged into the agent's tool list and dispatched by name.

use crate::domain::value_objects::ToolSpec;

#[async_trait::async_trait]
pub trait ToolBackendPort: Send + Sync {
    /// Tools this backend offers. Names must not collide with built-ins.
    fn tool_specs(&self) -> Vec<ToolSpec>;
    /// True when `name` belongs to this backend.
    fn owns(&self, name: &str) -> bool;
    /// Execute one call; the returned string goes back to the model verbatim.
    async fn call_tool(&self, name: &str, arguments: &str) -> String;
}
