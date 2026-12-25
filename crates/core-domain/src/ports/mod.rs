#![allow(dead_code)]

mod config_store;
mod file_system;
mod llm;
mod permission_decider;
mod secrets_vault;
mod session;
mod shell;
mod tool_backend;
mod tool_observer;

// Re-exports form the hexagonal "driven interface" surface that infrastructure
// adapters implement and application services consume.
pub use config_store::{
    AgentKind, ConfigStoreError, ConfigStorePort, HarxesConfig, HookRule, HooksConfig, ProviderConfig,
    EFFORT_LEVELS,
};
pub use file_system::{FileList, FileSystemPort, FsError, TextMatch, TextSearchResult};
pub use llm::{AgentResponse, LlmError, LlmPort, TextDeltaSink};
pub use permission_decider::{PermissionDecider, Verdict};
pub use secrets_vault::{keys, ApiKeyPort, SecretsVaultPort};
pub use session::{SessionRecord, SessionStoreError, SessionStorePort, TurnUsage};
pub use shell::{CommandOutput, SandboxAccess, ShellError, ShellExitStatus, ShellPort};
pub use tool_backend::{ImageStorePort, ToolApproval, ToolBackendPort, ToolReply, WEB_NOTICE};
pub use tool_observer::ToolObserver;
