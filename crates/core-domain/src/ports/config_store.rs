use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub base_url: String,
    pub default_model: String,
    pub api_key_env: String,
}

/// One command to run around tool calls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRule {
    /// Tools it applies to, as `Edit|Write` or `mcp__github__*`. All when
    /// empty.
    #[serde(default)]
    pub matcher: String,
    pub command: String,
    /// Folder of the plugin it comes from. Such hooks get their input and
    /// answer the way Claude Code's do.
    #[serde(skip)]
    pub plugin: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default)]
    pub pre_tool: Vec<HookRule>,
    #[serde(default)]
    pub post_tool: Vec<HookRule>,
    /// When a chat starts, or starts over from a summary. What these and the
    /// next print goes to the model.
    #[serde(default)]
    pub chat_start: Vec<HookRule>,
    /// When the user sends a message; these can refuse it.
    #[serde(default)]
    pub message: Vec<HookRule>,
    /// When a reply is done; these can ask for more work.
    #[serde(default)]
    pub stop: Vec<HookRule>,
}

/// A kind of subagent the model can choose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentKind {
    pub name: String,
    /// When to use it.
    pub description: String,
    pub instructions: String,
    /// Patterns of the tools it has. All when None.
    pub tools: Option<Vec<String>>,
}

/// Levels of [`HarxesConfig::reasoning_effort`].
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarxesConfig {
    pub active_provider: Option<String>,
    #[serde(default)]
    pub active_model: Option<String>,
    #[serde(default)]
    pub coding_mode: bool,
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// provider_id -> config
    #[serde(default)]
    pub providers: std::collections::BTreeMap<String, ProviderConfig>,
    /// Models of the active provider to try, in order, when the chosen one
    /// keeps failing.
    #[serde(default)]
    pub fallback_models: Vec<String>,
    /// Commands to run without asking: a first word such as `cargo`, or
    /// more of the command, such as `git push *`.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Commands never to run, as `git push` or `npm publish *`. They win over
    /// everything else, also when nothing needs approval.
    #[serde(default)]
    pub denied_commands: Vec<String>,
    /// Try commands in a sandbox before asking about them. On unless false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// Projects whose MCP servers may start: the path of the file that names
    /// them, and its text when that was allowed.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub trusted_mcp: std::collections::BTreeMap<String, String>,
    /// How hard the model thinks: low, medium, high, xhigh or max. The
    /// model's own default when missing.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// OpenRouter model that makes images. A cheap one when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_model: Option<String>,
    /// Commands run before and after tool calls, chosen by tool name.
    #[serde(default)]
    pub hooks: HooksConfig,
    /// Shell command run before every tool call; a non-zero exit blocks the
    /// tool. Gets HARXES_TOOL and HARXES_TOOL_ARGS in its environment.
    #[serde(default)]
    pub pre_tool_hook: Option<String>,
    /// Shell command run after every tool call. When it fails, the model is
    /// shown its output.
    #[serde(default)]
    pub post_tool_hook: Option<String>,
    /// Desktop app theme: "light" (default) or "dark".
    #[serde(default)]
    pub desktop_theme: Option<String>,
    /// Terminal app theme: "dark" (default) or "light".
    #[serde(default)]
    pub terminal_theme: Option<String>,
}

impl HarxesConfig {
    /// All hooks, the two single ones included.
    pub fn all_hooks(&self) -> HooksConfig {
        let mut hooks = self.hooks.clone();
        let rule = |command: &String| HookRule {
            matcher: String::new(),
            command: command.clone(),
            plugin: None,
        };
        hooks.pre_tool.extend(self.pre_tool_hook.iter().map(rule));
        hooks.post_tool.extend(self.post_tool_hook.iter().map(rule));
        hooks
    }
}

/// Driven port (hexagonal): persistence of user preferences (which provider is
/// active etc.). Concrete implementors store JSON in `~/.harxes/config.json`.
pub trait ConfigStorePort: Send + Sync {
    fn load(&self) -> HarxesConfig;
    fn save(&self, config: &HarxesConfig) -> Result<(), ConfigStoreError>;
}

#[derive(Debug)]
pub enum ConfigStoreError {
    Io(String),
}

impl std::fmt::Display for ConfigStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "config store io error: {msg}"),
        }
    }
}

impl std::error::Error for ConfigStoreError {}

#[cfg(test)]
mod tests {
    use super::HarxesConfig;

    #[test]
    fn config_without_active_model_remains_compatible() {
        let config: HarxesConfig = serde_json::from_str(
            r#"{"active_provider":"anthropic","github_oauth_client_id":"legacy","providers":{}}"#,
        )
        .unwrap();
        assert_eq!(config.active_provider.as_deref(), Some("anthropic"));
        assert_eq!(config.active_model, None);
        assert!(!config.coding_mode);
        assert_eq!(config.workspace_path, None);
    }
}
