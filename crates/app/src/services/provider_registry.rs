use serde::Serialize;

/// A statically-known provider descriptor. The registry acts as a Strategy
/// factory: the CLI picks one based on the active config and builds the
/// corresponding infrastructure adapter.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub base_url: &'static str,
    pub default_model: &'static str,
    pub api_key_env_var: &'static str,
}

pub const ANTHROPIC: ProviderDescriptor = ProviderDescriptor {
    id: "anthropic",
    display_name: "Anthropic Claude",
    base_url: "https://api.anthropic.com/v1/messages",
    default_model: "claude-sonnet-5-6",
    api_key_env_var: "ANTHROPIC_API_KEY",
};

pub const OPENAI: ProviderDescriptor = ProviderDescriptor {
    id: "openai",
    display_name: "OpenAI GPT",
    base_url: "https://api.openai.com/v1/responses",
    default_model: "gpt-6.2-sol",
    api_key_env_var: "OPENAI_API_KEY",
};

pub const COPILOT: ProviderDescriptor = ProviderDescriptor {
    id: "copilot",
    display_name: "GitHub Copilot",
    base_url: "",
    default_model: "auto",
    api_key_env_var: "HARXES_GITHUB_COPILOT_TOKEN",
};

/// OpenAI's models on a ChatGPT plan, used by signing in instead of a key.
pub const CHATGPT: ProviderDescriptor = ProviderDescriptor {
    id: "chatgpt",
    display_name: "ChatGPT",
    base_url: "https://api.openai.com/v1/responses",
    default_model: "gpt-6.2-sol",
    api_key_env_var: "",
};

pub const GEMINI: ProviderDescriptor = ProviderDescriptor {
    id: "gemini",
    display_name: "Google Gemini",
    base_url: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    default_model: "gemini-helium",
    api_key_env_var: "GEMINI_API_KEY",
};

pub const OPENROUTER: ProviderDescriptor = ProviderDescriptor {
    id: "openrouter",
    display_name: "OpenRouter",
    base_url: "https://openrouter.ai/api/v1/chat/completions",
    default_model: "openrouter/auto",
    api_key_env_var: "OPENROUTER_API_KEY",
};

/// Models that run on this computer: no key, no account, no network. Which
/// ones there are, only the server knows.
pub const LOCAL: ProviderDescriptor = ProviderDescriptor {
    id: "local",
    display_name: "This computer",
    base_url: "",
    default_model: "",
    api_key_env_var: "",
};

pub const OLLAMA: ProviderDescriptor = ProviderDescriptor {
    id: "ollama",
    display_name: "Ollama",
    base_url: "http://localhost:11434/v1/chat/completions",
    default_model: "",
    api_key_env_var: "",
};

pub const LM_STUDIO: ProviderDescriptor = ProviderDescriptor {
    id: "lmstudio",
    display_name: "LM Studio",
    base_url: "http://localhost:1234/v1/chat/completions",
    default_model: "",
    api_key_env_var: "",
};

/// Registry / simple factory over known providers.
pub struct ProviderRegistry;

impl ProviderRegistry {
    pub fn all() -> Vec<ProviderDescriptor> {
        vec![
            COPILOT.clone(),
            CHATGPT.clone(),
            ANTHROPIC.clone(),
            OPENAI.clone(),
            GEMINI.clone(),
            OPENROUTER.clone(),
            LOCAL.clone(),
            OLLAMA.clone(),
            LM_STUDIO.clone(),
        ]
    }

    pub fn find(id: &str) -> Option<ProviderDescriptor> {
        Self::all().into_iter().find(|p| p.id == id)
    }
}
