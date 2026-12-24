use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub base_url: String,
    pub default_model: String,
    pub api_key_env: String,
}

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
    /// Shell command words the user chose to always allow without asking.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Shell command run before every tool call; a non-zero exit blocks the
    /// tool. Gets HARXES_TOOL and HARXES_TOOL_ARGS in its environment.
    #[serde(default)]
    pub pre_tool_hook: Option<String>,
    /// Shell command run after every tool call (informational; exit ignored).
    #[serde(default)]
    pub post_tool_hook: Option<String>,
    /// Desktop app theme: "light" (default) or "dark".
    #[serde(default)]
    pub desktop_theme: Option<String>,
    /// Terminal app theme: "dark" (default) or "light".
    #[serde(default)]
    pub terminal_theme: Option<String>,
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
