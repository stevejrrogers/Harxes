//! Composition root: wires infrastructure adapters into application ports,
//! resolving providers from both the static registry and on-disk config so
//! custom/OpenAI-compatible endpoints (e.g. LiteLLM proxy) are supported.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::mcp;
use harxes_app::ports::AgentPort;
use harxes_app::services::provider_registry::{ProviderDescriptor, ProviderRegistry};
use harxes_app::usecases::agent_loop::{AgentLoop, LoopLimits};
use harxes_core_domain::ports::{
    ApiKeyPort, ConfigStorePort, LlmPort, SecretsVaultPort, ToolBackendPort,
};
use harxes_core_domain::ports::{ProviderConfig, SandboxAccess, Verdict};
use harxes_infra_auth::oauth::{LoginKey, Service};
use harxes_infra_auth::EnvSecretsVault;
use harxes_infra_fs::{HostFileSystem, WorkspaceFileSystem};
use harxes_infra_llm::providers::{
    anthropic::AnthropicClient, openai::OpenAiClient, responses::ResponsesClient,
};
use harxes_infra_session::JsonConfigStore;
use harxes_infra_shell::TokioCommandShell;

/// A resolved provider target: either a built-in one or one defined by user
/// configuration pointing at any OpenAI-compatible endpoint (LiteLLM etc.).
#[derive(Debug, Clone)]
pub enum ResolvedProvider {
    Native(ProviderDescriptor),
    Custom(ProviderConfig),
}

impl ResolvedProvider {
    pub fn id(&self) -> &str {
        match self {
            ResolvedProvider::Native(d) => d.id,
            ResolvedProvider::Custom(c) => &c.id,
        }
    }
}

/// Default location of the user configuration file directory.
pub fn default_config_dir() -> String {
    if let Some(path) = std::env::var_os("HARXES_HOME") {
        return std::path::PathBuf::from(path)
            .to_string_lossy()
            .into_owned();
    }

    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let home = home
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            Some(std::path::PathBuf::from(drive).join(path).into_os_string())
        })
        .expect("could not determine the user home directory");

    std::path::PathBuf::from(home)
        .join(".harxes")
        .to_string_lossy()
        .into_owned()
}

/// Seed content for shared workspace memory (.harxes/agents/NOTES.md).
const NOTES_TEMPLATE: &str = r#"# Shared agent memory

This file is shared across sessions. Use /remember to add notes that any
future session of Harxes (or another agent) should know about this project.
"#;

/// Create the folder for notes and chats, `.harxes`. Existing files are never
/// overwritten, and nothing else is added to the project.
pub fn ensure_project_scaffold() {
    use std::path::PathBuf;
    // .harxes/ agent workspace: memory + per-session context.
    let harxes = PathBuf::from(".harxes");
    let _ = std::fs::create_dir_all(harxes.join("agents"));
    let _ = std::fs::create_dir_all(harxes.join("sessions"));
    // Seed shared workspace memory file with guidance if absent.
    let notes = harxes.join("agents").join("NOTES.md");
    if !notes.exists() {
        let _ = std::fs::write(&notes, NOTES_TEMPLATE);
    }
}

/// Load providers defined on disk (`~/.harxes/config.json`), merging them with
/// the static built-in registry.
fn load_custom_providers() -> Vec<ResolvedProvider> {
    let store = JsonConfigStore::new(default_config_dir());
    let cfg = store.load();
    let mut out: Vec<ResolvedProvider> = vec![];
    for (_id, pc) in cfg.providers {
        out.push(ResolvedProvider::Custom(pc));
    }
    // built-ins last so CLI --provider can still find native ones by id.
    for d in ProviderRegistry::all() {
        if !out.iter().any(|r| r.id() == d.id) {
            out.push(ResolvedProvider::Native(d));
        }
    }
    out
}

/// Resolve a provider by id from config first, then the built-in registry.
pub fn resolve_provider(id: &str) -> Result<ResolvedProvider, String> {
    let all = load_custom_providers();
    all.into_iter()
        .find(|r| r.id() == id)
        .ok_or_else(|| format!("unknown provider: {id}"))
}

/// Build the concrete LLM adapter for a resolved provider, reading its API key
/// from the environment via [`EnvSecretsVault`].
fn override_url(rp: ResolvedProvider, url: &str) -> ResolvedProvider {
    match rp {
        ResolvedProvider::Native(d) => {
            let cfg = ProviderConfig {
                id: d.id.to_string(),
                base_url: url.to_string(),
                default_model: d.default_model.to_string(),
                api_key_env: d.api_key_env_var.to_string(),
            };
            ResolvedProvider::Custom(cfg)
        }
        ResolvedProvider::Custom(mut c) => {
            c.base_url = url.to_string();
            ResolvedProvider::Custom(c)
        }
    }
}

/// The user's hooks, and those of plugins.
pub fn all_hooks(
    config: &harxes_core_domain::ports::HarxesConfig,
) -> harxes_core_domain::ports::HooksConfig {
    if harxes_infra_fs::plugins::plain() {
        return Default::default();
    }
    let mut hooks = config.all_hooks();
    for plugin in harxes_infra_fs::plugins::installed(std::path::Path::new(&default_config_dir())) {
        let (more, _) = plugin.hooks();
        hooks.pre_tool.extend(more.pre_tool);
        hooks.post_tool.extend(more.post_tool);
        hooks.chat_start.extend(more.chat_start);
        hooks.message.extend(more.message);
        hooks.stop.extend(more.stop);
    }
    hooks
}

/// The hooks that run with the user's messages, for every engine.
pub fn message_hooks(project: Option<&std::path::Path>) -> harxes_app::services::hooks::ToolHooks {
    let home = default_config_dir();
    let hooks = all_hooks(&JsonConfigStore::new(home.clone()).load());
    let directory = project.unwrap_or(std::path::Path::new(&home)).to_path_buf();
    let shell = Arc::new(TokioCommandShell::new(30));
    harxes_app::services::hooks::ToolHooks::new(shell, directory, hooks)
}

/// The plugin command, in every interface: nothing to list them, `add SOURCE
/// [NAME]` to look at one, `allow` to install it, `remove NAME`. Also says
/// whether the agent has to be started again.
pub fn plugin_command(argument: &str) -> Result<(String, bool), String> {
    use harxes_infra_fs::plugins;
    let home = default_config_dir();
    let home = std::path::Path::new(&home);
    let words: Vec<&str> = argument.split_whitespace().collect();
    match words[..] {
        [] | ["list"] => {
            let all = plugins::installed(home);
            let all: Vec<String> = all.iter().map(plugins::Plugin::describe).collect();
            let none = "No plugins. Add one with `add owner/repo`, a Git address or a folder.";
            Ok(match all.is_empty() {
                true => (none.into(), false),
                false => (all.join("\n\n"), false),
            })
        }
        ["add", source] => plugins::fetch(home, source, None).map(|one| (one.describe(), false)),
        ["add", source, name] => {
            plugins::fetch(home, source, Some(name)).map(|one| (one.describe(), false))
        }
        ["allow"] => plugins::allow(home).map(|one| (format!("Installed {}.", one.name), true)),
        ["remove", name] => {
            plugins::remove(home, name).map(|()| (format!("Removed {name}."), true))
        }
        _ => Err("Use add SOURCE [NAME], allow, remove NAME, or nothing to list them.".into()),
    }
}

/// What an editor adds to the agent.
#[derive(Clone, Default)]
pub struct Extras {
    pub backends: Vec<Arc<dyn ToolBackendPort>>,
    pub servers: std::collections::HashMap<String, harxes_infra_mcp::McpServerConfig>,
}

/// OpenAI's own service gets its Responses API, also when an older config names
/// Chat Completions, which refuses tools with newer models.
fn openai_client(url: &str, key: Arc<dyn ApiKeyPort>, effort: Option<String>) -> Arc<dyn LlmPort> {
    let url = url.trim_end_matches('/');
    let url = match url.strip_prefix("https://api.openai.com/") {
        Some("v1/chat/completions") => "https://api.openai.com/v1/responses",
        _ => url,
    };
    if url.ends_with("/responses") {
        Arc::new(ResponsesClient::new(url, key).with_effort(effort))
    } else {
        Arc::new(OpenAiClient::new(url, key).with_effort(effort))
    }
}

/// A saved key, or a sign-in, for a provider.
fn key_for(id: &str, env: &str, url: &str) -> Option<Arc<dyn ApiKeyPort>> {
    if !env.is_empty() {
        if let Some(key) = EnvSecretsVault.get_secret(env) {
            return Some(Arc::new(key));
        }
    }
    let login = LoginKey::new(&sign_in_service(id, url)?, default_config_dir())?;
    Some(Arc::new(login))
}

/// Reads the key when it is needed, as the system may ask the user then.
struct OpenRouterKey;

#[async_trait::async_trait]
impl ApiKeyPort for OpenRouterKey {
    async fn api_key(&self) -> Result<String, String> {
        let read = || EnvSecretsVault.get_secret(harxes_infra_auth::oauth::OPENROUTER_KEY);
        let key = tokio::task::spawn_blocking(read).await.ok().flatten();
        key.ok_or("OpenRouter is not connected; it makes the images".into())
    }
}

/// The tool that makes images, with every provider once OpenRouter is
/// connected.
fn image_tool(
    config: &harxes_core_domain::ports::HarxesConfig,
    files: Arc<dyn harxes_core_domain::ports::FileSystemPort>,
) -> Option<Arc<dyn ToolBackendPort>> {
    use harxes_infra_llm::images::{ImageBackend, DEFAULT_MODEL, OPENROUTER_IMAGES};
    let connected = EnvSecretsVault.knows(harxes_infra_auth::oauth::OPENROUTER_KEY);
    let model = config.image_model.clone();
    connected.then(|| -> Arc<dyn ToolBackendPort> {
        let model = model.unwrap_or_else(|| DEFAULT_MODEL.into());
        let key = Arc::new(OpenRouterKey);
        Arc::new(ImageBackend::new(OPENROUTER_IMAGES, model, key, files))
    })
}

/// The server a provider's models run on, when that is this computer.
fn local_server(id: &str) -> Option<harxes_infra_llm::providers::local::Server> {
    use harxes_infra_llm::providers::local::Server;
    match id {
        "ollama" => Some(Server::Ollama),
        "lmstudio" => Some(Server::LmStudio),
        _ => None,
    }
}

/// Whether a provider needs no key, account or network.
pub fn is_local(id: &str) -> bool {
    id == "local" || local_server(id).is_some()
}

/// The first way to run models here that is ready now: Harxes' own, or a
/// server that is running.
#[allow(dead_code)] // For the desktop app's first page.
pub fn running_local() -> Option<&'static str> {
    use harxes_infra_llm::store;
    let home = default_config_dir();
    let home = std::path::Path::new(&home);
    if store::engine(home).is_some() && !store::models(home).is_empty() {
        return Some("local");
    }
    use harxes_app::services::provider_registry::{LM_STUDIO, OLLAMA};
    [(OLLAMA, 11434), (LM_STUDIO, 1234)]
        .into_iter()
        .find(|(_, port)| {
            let address = std::net::SocketAddr::from(([127, 0, 0, 1], *port));
            let patience = std::time::Duration::from_millis(150);
            std::net::TcpStream::connect_timeout(&address, patience).is_ok()
        })
        .map(|(provider, _)| provider.id)
}

pub fn build_llm(
    rp: &ResolvedProvider,
    effort: Option<String>,
) -> Result<Arc<dyn LlmPort>, String> {
    if rp.id() == "local" {
        let home = default_config_dir();
        return Ok(Arc::new(
            harxes_infra_llm::providers::builtin::BuiltInClient::new(home).with_effort(effort),
        ));
    }
    if let Some(server) = local_server(rp.id()) {
        let url = match rp {
            ResolvedProvider::Native(found) => found.base_url,
            ResolvedProvider::Custom(found) => &found.base_url,
        };
        return Ok(Arc::new(
            harxes_infra_llm::providers::local::LocalClient::new(server, url),
        ));
    }
    match rp {
        ResolvedProvider::Native(d) => {
            if d.id == "copilot" {
                return Err("GitHub Copilot uses the official Copilot SDK agent.".into());
            }
            let key = key_for(d.id, d.api_key_env_var, d.base_url).ok_or_else(|| match d.id {
                "chatgpt" => "Sign in with ChatGPT first".to_string(),
                _ => format!("{} needs an API key", d.display_name),
            })?;
            match d.id {
                "anthropic" => Ok(Arc::new(
                    AnthropicClient::new(d.base_url, key).with_effort(effort),
                )),
                _ => Ok(openai_client(d.base_url, key, effort)),
            }
        }
        ResolvedProvider::Custom(c) => {
            // Local servers often need no key at all.
            let key = key_for(&c.id, &c.api_key_env, &c.base_url)
                .unwrap_or_else(|| Arc::new(String::new()));
            // A native provider overridden with --base-url keeps its own wire
            // protocol: Anthropic speaks Anthropic even on a custom URL.
            if c.id == "anthropic" {
                return Ok(Arc::new(
                    AnthropicClient::new(c.base_url.clone(), key).with_effort(effort),
                ));
            }
            // Any OpenAI-compatible endpoint (LiteLLM proxy, local model server).
            Ok(openai_client(&c.base_url, key, effort))
        }
    }
}

/// How to sign in to a provider through the browser, for those that let other
/// apps do so. Copilot has its own way.
pub fn sign_in_service(id: &str, url: &str) -> Option<Service> {
    match id {
        "chatgpt" if url.starts_with("https://api.openai.com/") => Some(Service::ChatGpt),
        "openrouter" => Some(Service::OpenRouter),
        "litellm" => Some(Service::LiteLlm(url.to_string())),
        _ => None,
    }
}

pub fn provider_name(id: &str) -> String {
    match ProviderRegistry::find(id) {
        Some(provider) => provider.display_name.to_string(),
        None if id == "litellm" => "LiteLLM".into(),
        None => id.to_string(),
    }
}

/// What a provider takes to connect, in a few words.
pub fn connects_with(id: &str) -> &'static str {
    match id {
        "copilot" => "Sign in with GitHub",
        "chatgpt" => "Sign in with ChatGPT",
        "openrouter" => "Sign in, or an API key",
        "litellm" => "Proxy address and key",
        "local" => "Harxes runs the model itself: offline, no key",
        "ollama" | "lmstudio" => "Its server on this computer: offline, no key",
        "anthropic" | "openai" | "gemini" => "API key",
        _ => "Your own endpoint",
    }
}

/// Save where a LiteLLM proxy is, keeping its model if one was chosen.
pub fn save_litellm(address: &str) -> Result<(), String> {
    let store = JsonConfigStore::new(default_config_dir());
    let mut config = store.load();
    let earlier = config.providers.get("litellm");
    let provider = ProviderConfig {
        id: "litellm".into(),
        base_url: litellm_endpoint(address),
        default_model: earlier.map_or(String::new(), |p| p.default_model.clone()),
        api_key_env: LITELLM_KEY.into(),
    };
    config.providers.insert("litellm".into(), provider);
    store.save(&config).map_err(|error| error.to_string())
}

pub const LITELLM_KEY: &str = "LITELLM_API_KEY";

/// Where a provider's keys are made.
pub fn key_page(id: &str) -> Option<&'static str> {
    match id {
        "anthropic" => Some("https://platform.claude.com/settings/keys"),
        "openai" => Some("https://platform.openai.com/api-keys"),
        "gemini" => Some("https://aistudio.google.com/apikey"),
        "openrouter" => Some("https://openrouter.ai/settings/keys"),
        _ => None,
    }
}

/// The chat endpoint for a LiteLLM address however it was typed: with or
/// without a scheme, `/v1` or the full path.
pub fn litellm_endpoint(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    let base = ["/chat/completions", "/v1"]
        .iter()
        .fold(address, |rest, end| rest.strip_suffix(end).unwrap_or(rest));
    let local = ["localhost", "127.", "0.0.0.0", "192.168.", "10."];
    let base = if base.contains("://") {
        base.to_string()
    } else if local.iter().any(|host| base.starts_with(host)) {
        format!("http://{base}")
    } else {
        format!("https://{base}")
    };
    format!("{base}/v1/chat/completions")
}

/// Default provider id when none is given.
pub fn default_provider_id() -> String {
    let store = JsonConfigStore::new(default_config_dir());
    // Before one is chosen: a provider whose key is set, else the one that
    // only needs signing in.
    store.load().active_provider.unwrap_or_else(|| {
        let keyed = ["anthropic", "openai", "gemini"].into_iter().find(|id| {
            ProviderRegistry::find(id)
                .is_some_and(|p| EnvSecretsVault.get_secret(p.api_key_env_var).is_some())
        });
        keyed.unwrap_or("copilot").to_string()
    })
}

/// Result of assembly: a wired agent (as an abstraction) plus provider info.
pub struct Wiring {
    pub agent: Arc<dyn AgentPort>,
    pub provider_id: String,
    pub limits: LoopLimits,
    /// Live view of tools currently executing (shared with the TUI).
    pub active_tools: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The running turn so far, for drawing steps as they happen.
    pub live: Arc<std::sync::Mutex<crate::ui::LiveTurn>>,
    /// Interactive approval gate for dangerous operations.
    pub approval_gate: Arc<ApprovalGate>,
    /// Permission decider behind the gate (carries the "always allow" list).
    pub decider: Arc<GateDecider>,
    /// MCP servers and how they are doing.
    pub mcp: BTreeMap<String, mcp::Entry>,
}

/// Assemble a fully-wired agent for the given (optional) provider id. The CLI
/// receives the agent through the [`AgentPort`] abstraction, not a concrete type.
pub fn assemble(cli_provider: Option<&str>, cli_base_url: Option<&str>) -> Result<Wiring, String> {
    assemble_with_workspace(
        cli_provider,
        cli_base_url,
        None,
        true,
        false,
        &Extras::default(),
    )
}

/// Assemble an agent with optional workspace scoping and tool permissions.
pub fn assemble_with_workspace(
    cli_provider: Option<&str>,
    cli_base_url: Option<&str>,
    workspace: Option<&std::path::Path>,
    tools_enabled: bool,
    require_bash_approval: bool,
    extras: &Extras,
) -> Result<Wiring, String> {
    let pid = match cli_provider {
        Some(p) => p.to_string(),
        None => default_provider_id(),
    };
    let mut rp = resolve_provider(&pid)?;
    let current = std::env::current_dir().ok();
    let mut mcp = if tools_enabled && !harxes_infra_fs::plugins::plain() {
        mcp::entries(workspace.or(current.as_deref()), &extras.servers)
    } else {
        BTreeMap::new()
    };
    if pid == "copilot" {
        if cli_base_url.is_some() {
            return Err("GitHub Copilot does not support a custom API endpoint.".into());
        }
        let token = EnvSecretsVault.get_stored_secret(crate::copilot::TOKEN_KEY);
        let workspace = if tools_enabled {
            Some(match workspace {
                Some(path) => path.to_path_buf(),
                None => std::env::current_dir()
                    .map_err(|error| format!("Could not determine workspace: {error}"))?,
            })
        } else {
            None
        };
        let approval_gate = Arc::new(ApprovalGate::default());
        let decider = Arc::new(GateDecider::new(approval_gate.clone()));
        let active_tools = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let live = Arc::new(std::sync::Mutex::new(crate::ui::LiveTurn::default()));
        let observer = Arc::new(crate::ui::LiveToolObserver {
            active: active_tools.clone(),
            live: live.clone(),
        });
        let mut backends = extras.backends.clone();
        if let Some(root) = &workspace {
            let config = JsonConfigStore::new(default_config_dir()).load();
            let files = WorkspaceFileSystem::new(root).map_err(|error| error.to_string())?;
            backends.extend(image_tool(&config, Arc::new(files)));
        }
        let agent: Arc<dyn AgentPort> = Arc::new(crate::copilot::CopilotAgent::new(
            token,
            workspace,
            approval_gate.clone(),
            decider.clone(),
            observer,
            backends,
            mcp::allowed(&mcp),
        ));
        return Ok(Wiring {
            agent,
            provider_id: pid,
            limits: LoopLimits::default(),
            active_tools,
            live,
            approval_gate,
            decider,
            mcp,
        });
    }
    if let Some(url) = cli_base_url {
        rp = override_url(rp, url);
    }
    let config = JsonConfigStore::new(default_config_dir()).load();
    let llm = build_llm(&rp, config.reasoning_effort.clone())?;
    let fsys: Arc<dyn harxes_core_domain::ports::FileSystemPort> = match workspace {
        Some(path) => Arc::new(WorkspaceFileSystem::new(path).map_err(|error| error.to_string())?),
        None => Arc::new(HostFileSystem),
    };
    // With a model on this computer nothing leaves it: no web search, and no
    // images made elsewhere.
    let online = !is_local(rp.id());
    let images = match tools_enabled && online {
        true => image_tool(&config, fsys.clone()),
        false => None,
    };
    let active_tools: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let live = Arc::new(std::sync::Mutex::new(crate::ui::LiveTurn::default()));
    let observer = crate::ui::LiveToolObserver {
        active: active_tools.clone(),
        live: live.clone(),
    };
    let approval_gate = Arc::new(ApprovalGate::default());
    let decider = Arc::new(GateDecider::new(approval_gate.clone()));
    let shell = Arc::new(TokioCommandShell::new(120).with_network(decider.clone()));
    let mut agent_loop = AgentLoop::new(llm, shell, fsys)
        .with_working_directory(workspace.unwrap_or_else(|| std::path::Path::new(".")))
        .with_tools_enabled(tools_enabled)
        .with_image_store(Arc::new(harxes_infra_fs::images::ImageStore::new(
            default_config_dir(),
        )))
        .with_fallback_models(config.fallback_models.clone())
        .with_bash_approval(require_bash_approval)
        .with_write_approval(tools_enabled)
        .with_agent_kinds(harxes_infra_fs::plugins::agents(
            std::path::Path::new(&default_config_dir()),
            workspace.or(current.as_deref()),
        ))
        .with_tool_hooks(all_hooks(&config));
    if online {
        agent_loop =
            agent_loop.with_tool_backend(Arc::new(harxes_infra_web::WebBackend::default()));
    }
    for backend in extras.backends.iter().chain(&images) {
        agent_loop = agent_loop.with_tool_backend(backend.clone());
    }
    let servers = mcp::allowed(&mcp);
    if !servers.servers.is_empty() {
        let backend = harxes_infra_mcp::McpBackend::connect(servers);
        for (name, state) in backend.status() {
            if let Some(entry) = mcp.get_mut(&name) {
                entry.state = match state {
                    Ok(tools) => mcp::State::Ready(Some(tools)),
                    Err(error) => mcp::State::Failed(error),
                };
            }
        }
        agent_loop = agent_loop.with_tool_backend(Arc::new(backend));
    }
    let agent: Arc<dyn AgentPort> = Arc::new(
        // Each UI saves its own session, so the loop itself persists nothing.
        agent_loop
            .with_decider(decider.clone())
            .with_observer(Arc::new(observer)),
    );
    Ok(Wiring {
        agent,
        provider_id: pid.clone(),
        limits: LoopLimits::default(),
        active_tools,
        live,
        approval_gate,
        decider,
        mcp,
    })
}

/// Effective model for a resolved provider; CLI override wins, else descriptor default.
pub fn effective_model(rp: &ResolvedProvider, cli_model: Option<&str>) -> String {
    if let Some(m) = cli_model {
        return m.to_string();
    }
    match rp {
        ResolvedProvider::Native(d) => d.default_model.to_string(),
        ResolvedProvider::Custom(c) => c.default_model.clone(),
    }
}

/// Enumerate all provider ids available (native + custom from config).
pub fn available_providers() -> Vec<String> {
    let mut ids: Vec<String> = ProviderRegistry::all()
        .iter()
        .map(|provider| provider.id.to_string())
        .chain(["litellm".to_string()])
        .collect();
    for provider in load_custom_providers() {
        if !ids.iter().any(|id| id == provider.id()) {
            ids.push(provider.id().to_string());
        }
    }
    ids
}

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionMode {
    /// Ask before edits and before commands that can change something.
    #[default]
    Ask,
    /// Apply file edits without asking; still ask before commands.
    AcceptEdits,
    /// Research only: edits are refused, commands still ask.
    Plan,
    /// Never ask.
    Auto,
}

impl PermissionMode {
    pub const ALL: [Self; 4] = [Self::Ask, Self::AcceptEdits, Self::Plan, Self::Auto];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask first",
            Self::AcceptEdits => "Accept edits",
            Self::Plan => "Plan",
            Self::Auto => "Skip approvals",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Ask => "Ask before edits and commands",
            Self::AcceptEdits => "Edit files freely, ask before commands",
            Self::Plan => "Explore and propose a plan, no edits",
            Self::Auto => "Run everything without asking",
        }
    }

    /// The next mode when cycling with Shift+Tab. `Auto` is left out: it must
    /// be a deliberate choice, not one keypress too many.
    pub fn next(self) -> Self {
        match self {
            Self::Ask => Self::AcceptEdits,
            Self::AcceptEdits => Self::Plan,
            Self::Plan | Self::Auto => Self::Ask,
        }
    }

    /// Extra system prompt for this mode.
    pub fn instructions(self) -> &'static str {
        match self {
            Self::Plan => "\n\nPlan mode is on. Do not edit files or run commands that change anything; edits are refused. Investigate with the read and search tools, then reply with a concrete step-by-step plan and the files it touches, and wait for the user to approve it.",
            _ => "",
        }
    }

    /// The answer this mode gives without asking, if it has one.
    fn answer(self, kind: RequestKind) -> Option<bool> {
        match (self, kind) {
            (Self::Auto, _) | (Self::AcceptEdits, RequestKind::Edit) => Some(true),
            (Self::Plan, RequestKind::Edit) => Some(false),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequestKind {
    Edit,
    #[default]
    Command,
}

/// Interactive approval gate: blocks an operation until the TUI user replies.
#[derive(Debug, Default)]
pub struct ApprovalGate {
    inner: std::sync::Mutex<Vec<Request>>,
    wake: std::sync::Condvar,
    next_id: std::sync::atomic::AtomicU64,
    mode: std::sync::Mutex<PermissionMode>,
}

#[derive(Debug, Default)]
struct Request {
    id: u64,
    kind: RequestKind,
    description: String,
    /// First token of the shell command, when the request is a bash run.
    /// Lets the UI offer "always allow this command" persistence.
    command_word: Option<String>,
    allowed: Option<bool>,
    /// What the user made of a proposed change.
    revised: Option<String>,
}

/// A request that waits for the user.
#[allow(dead_code)] // For editors; the desktop app reads the gate directly.
pub struct PendingRequest {
    pub id: u64,
    pub kind: RequestKind,
    pub description: String,
    pub command_word: Option<String>,
}

impl ApprovalGate {
    /// Request approval for `description`; blocks the caller thread until a
    /// decision is made (or auto-denies if the process is shutting down).
    pub fn request(&self, description: &str) -> bool {
        self.request_with_command(description, None)
    }

    /// Request approval for a file edit.
    pub fn request_edit(&self, description: &str) -> bool {
        self.ask(RequestKind::Edit, description, None).0
    }

    pub fn mode(&self) -> PermissionMode {
        *self.mode.lock().unwrap()
    }

    /// Switch mode. Requests already waiting that the new mode decides are
    /// answered too.
    pub fn set_mode(&self, mode: PermissionMode) {
        let mut q = self.inner.lock().unwrap();
        *self.mode.lock().unwrap() = mode;
        for r in q.iter_mut().filter(|r| r.allowed.is_none()) {
            r.allowed = mode.answer(r.kind);
        }
        self.wake.notify_all();
    }

    /// Kind of the most recent pending request.
    pub fn pending_kind(&self) -> Option<RequestKind> {
        let q = self.inner.lock().unwrap();
        q.iter().rev().find(|r| r.allowed.is_none()).map(|r| r.kind)
    }

    /// Like [`Self::request`], carrying the shell command word so the UI can
    /// offer to allow that command permanently.
    pub fn request_with_command(&self, description: &str, command_word: Option<String>) -> bool {
        self.ask(RequestKind::Command, description, command_word).0
    }

    fn ask(
        &self,
        kind: RequestKind,
        description: &str,
        command_word: Option<String>,
    ) -> (bool, Option<String>) {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut q = self.inner.lock().unwrap();
        // Read under the queue lock, so a mode switch cannot slip in between.
        if let Some(answer) = self.mode().answer(kind) {
            return (answer, None);
        }
        q.push(Request {
            id,
            kind,
            description: description.to_string(),
            command_word,
            allowed: None,
            revised: None,
        });
        loop {
            let index = q
                .iter()
                .position(|request| request.id == id)
                .expect("approval request remains queued until its caller consumes it");
            if let Some(allowed) = q[index].allowed {
                return (allowed, q.remove(index).revised);
            }
            q = self.wake.wait(q).unwrap();
        }
    }

    /// Command word of the most recent pending request, when it is a bash run.
    pub fn pending_command_word(&self) -> Option<String> {
        let q = self.inner.lock().unwrap();
        q.iter()
            .rev()
            .find(|r| r.allowed.is_none())
            .and_then(|r| r.command_word.clone())
    }

    /// True when there is an outstanding request awaiting a decision.
    pub fn has_pending(&self) -> Option<String> {
        let q = self.inner.lock().unwrap();
        q.iter()
            .rev()
            .find(|r| r.allowed.is_none())
            .map(|r| r.description.clone())
    }

    /// The oldest request still waiting, with an id to answer it by.
    #[allow(dead_code)] // Editors answer by id; the desktop app does not.
    pub fn next_pending(&self) -> Option<PendingRequest> {
        let q = self.inner.lock().unwrap();
        let request = q.iter().find(|r| r.allowed.is_none())?;
        Some(PendingRequest {
            id: request.id,
            kind: request.kind,
            description: request.description.clone(),
            command_word: request.command_word.clone(),
        })
    }

    #[allow(dead_code)] // As above.
    pub fn is_waiting(&self, id: u64) -> bool {
        let q = self.inner.lock().unwrap();
        q.iter().any(|r| r.id == id && r.allowed.is_none())
    }

    /// Answer exactly this request. False when it is no longer waiting.
    #[allow(dead_code)] // As above.
    pub fn answer(&self, id: u64, allowed: bool) -> bool {
        self.answer_with(id, allowed, None)
    }

    /// Like [`Self::answer`], with the contents the user wants instead.
    #[allow(dead_code)] // As above.
    pub fn answer_with(&self, id: u64, allowed: bool, revised: Option<String>) -> bool {
        let mut q = self.inner.lock().unwrap();
        let waiting = |r: &&mut Request| r.id == id && r.allowed.is_none();
        let Some(request) = q.iter_mut().find(waiting) else {
            return false;
        };
        request.allowed = Some(allowed);
        request.revised = revised;
        self.wake.notify_all();
        true
    }

    /// Resolve the most recent pending request with `allowed`.
    pub fn resolve(&self, allowed: bool) -> bool {
        let mut q = self.inner.lock().unwrap();
        if let Some(r) = q.iter_mut().rev().find(|r| r.allowed.is_none()) {
            r.allowed = Some(allowed);
            self.wake.notify_all();
            true
        } else {
            false
        }
    }

    /// Drop any pending requests (auto-deny so a blocked task can exit).
    #[allow(dead_code)]
    pub fn cancel_all(&self) {
        let mut q = self.inner.lock().unwrap();
        for r in q.iter_mut() {
            if r.allowed.is_none() {
                r.allowed = Some(false);
            }
        }
        self.wake.notify_all();
    }
}

/// Bridges [`ApprovalGate`] to the application's [`PermissionDecider`] port.
pub struct GateDecider {
    pub gate: Arc<ApprovalGate>,
    /// Command words allowed without asking ("always" decisions, persisted in
    /// config). Shared with the UI, which appends on a 'w' answer.
    pub allowed_commands: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// Patterns of commands never to run, whatever the mode.
    pub denied_commands: Vec<String>,
    /// Try commands in a sandbox before asking.
    pub sandbox: bool,
}

impl GateDecider {
    pub fn new(gate: Arc<ApprovalGate>) -> Self {
        let config = JsonConfigStore::new(default_config_dir()).load();
        let allowed = config.allowed_commands.into_iter().collect();
        Self {
            gate,
            allowed_commands: Arc::new(std::sync::Mutex::new(allowed)),
            denied_commands: config.denied_commands,
            sandbox: config.sandbox.unwrap_or(true),
        }
    }

    fn is_denied(&self, command: &str) -> bool {
        use harxes_app::services::patterns::line_contains;
        self.denied_commands
            .iter()
            .any(|p| line_contains(p, command))
    }

    /// Allowed earlier, or harmless.
    fn is_known(&self, command: &str) -> bool {
        use harxes_app::services::patterns::covers_command;
        is_read_only(command)
            || command_word(command).is_some_and(|word| {
                let allowed = self.allowed_commands.lock().unwrap();
                allowed.contains(&word) || allowed.iter().any(|p| covers_command(p, command))
            })
    }
}

/// First word of a shell command — the unit the "always allow" list works on.
/// First word of a command, used for the always-allow list. Returns None for
/// compound commands (`;`, `&&`, pipes, substitution, redirects, newlines):
/// "always allow ls" must never auto-approve `ls && rm -rf ~`.
pub fn command_word(command: &str) -> Option<String> {
    if command.chars().any(|c| {
        matches!(
            c,
            ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>' | '\n'
        )
    }) {
        return None;
    }
    command.split_whitespace().next().map(str::to_string)
}

/// Commands that only look at files inside the workspace, run without asking.
/// Deliberately narrow: one plain command, relative paths, no option that
/// writes a file or starts another program.
pub fn is_read_only(command: &str) -> bool {
    if command_word(command).is_none() || command.contains(['\\', '{', '~', '"', '\'']) {
        return false;
    }
    let mut words = command.split_whitespace();
    let known = match words.next() {
        Some("ls" | "pwd" | "wc" | "head" | "cat" | "grep" | "stat" | "du") => true,
        Some("git") => matches!(words.next(), Some("status" | "diff" | "log" | "show")),
        _ => false,
    };
    known
        && words.all(|word| {
            !word.starts_with('/')
                && !word.split('/').any(|part| part == "..")
                && !(word.starts_with('-') && (word.contains('/') || word.contains("..")))
                && !word.starts_with("--out")
                && !word.starts_with("--ext")
                && !word.starts_with("--no-index")
        })
}

impl harxes_core_domain::ports::PermissionDecider for GateDecider {
    fn decide_write(&self, path: &str) -> bool {
        self.gate.request_edit(&format!("write {path}"))
    }
    fn decide_write_with_preview(&self, path: &str, preview: &str) -> bool {
        self.gate
            .request_edit(&format!("Review proposed change to {path}:\n{preview}"))
    }
    fn decide_change(&self, operation: &str, path: &str, preview: &str) -> Verdict {
        let question = format!("Review proposed {operation} of {path}:\n{preview}");
        match self.gate.ask(RequestKind::Edit, &question, None) {
            (false, _) => Verdict::Refused,
            (true, None) => Verdict::Accepted,
            (true, Some(text)) => Verdict::Revised(text),
        }
    }
    fn decide_host(&self, host: &str) -> bool {
        let key = format!("net:{host}");
        let known = self.allowed_commands.lock().unwrap().contains(&key);
        known
            || self
                .gate
                .request_with_command(&format!("connect to {host}"), Some(key))
    }
    fn decide_tool(&self, approval: &harxes_core_domain::ports::ToolApproval) -> bool {
        let key = &approval.allow_key;
        if self.allowed_commands.lock().unwrap().contains(key) {
            return true;
        }
        self.gate
            .request_with_command(&approval.description, Some(key.clone()))
    }
    fn sandbox(&self, command: &str) -> Option<SandboxAccess> {
        if !self.sandbox || self.is_denied(command) || self.is_known(command) {
            return None;
        }
        // It may do on its own what edits may do in this mode, and no more.
        match self.gate.mode() {
            PermissionMode::Ask | PermissionMode::Plan => Some(SandboxAccess::ReadOnly),
            PermissionMode::AcceptEdits => Some(SandboxAccess::WriteProject),
            PermissionMode::Auto => None,
        }
    }
    fn decide_bash(&self, command: &str) -> bool {
        if self.is_denied(command) {
            return false;
        }
        if self.is_known(command) {
            return true;
        }
        let word = command_word(command);
        self.gate
            .request_with_command(&format!("run bash \"{command}\""), word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::ports::PermissionDecider;

    #[test]
    fn litellm_addresses_are_completed() {
        for (typed, endpoint) in [
            ("localhost:4000", "http://localhost:4000"),
            ("http://10.0.0.2:4000/", "http://10.0.0.2:4000"),
            ("https://ai.example.com/v1", "https://ai.example.com"),
            (
                "ai.example.com/v1/chat/completions",
                "https://ai.example.com",
            ),
        ] {
            let endpoint = format!("{endpoint}/v1/chat/completions");
            assert_eq!(litellm_endpoint(typed), endpoint);
        }
    }

    #[test]
    fn compound_commands_never_match_the_allowlist() {
        assert_eq!(command_word("ls -la"), Some("ls".to_string()));
        for cmd in [
            "ls && rm -rf ~",
            "ls; rm x",
            "ls | sh",
            "ls `rm x`",
            "ls $(rm x)",
            "ls > /etc/passwd",
            "ls\nrm x",
        ] {
            assert_eq!(command_word(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn only_plain_workspace_reads_skip_approval() {
        for cmd in [
            "ls -la src",
            "git status",
            "git diff --stat HEAD",
            "grep -rn main src",
        ] {
            assert!(is_read_only(cmd), "{cmd}");
        }
        for cmd in [
            "cat /etc/passwd",
            "cat ../secret",
            "cat ~/.ssh/id_rsa",
            "cat src/../../x",
            "cat '/etc/passwd'",
            "cat {/etc/passwd,x}",
            "grep -f/etc/passwd x",
            "git diff --output=x",
            "git diff --no-index a b",
            "git push",
            "git",
            "ls; rm x",
            "rm x",
            "env rm x",
        ] {
            assert!(!is_read_only(cmd), "{cmd}");
        }
    }

    #[test]
    fn modes_decide_edits_and_commands_separately() {
        let gate = Arc::new(ApprovalGate::default());
        gate.set_mode(PermissionMode::Plan);
        assert!(!gate.request_edit("edit"));

        // Switching to accept-edits answers a waiting edit, not a command.
        gate.set_mode(PermissionMode::Ask);
        let (g1, g2) = (gate.clone(), gate.clone());
        let edit = std::thread::spawn(move || g1.request_edit("edit"));
        let command = std::thread::spawn(move || g2.request("command"));
        while gate.inner.lock().unwrap().len() < 2 {
            std::thread::yield_now();
        }
        gate.set_mode(PermissionMode::AcceptEdits);
        assert!(edit.join().unwrap());
        assert_eq!(gate.has_pending().as_deref(), Some("command"));
        gate.resolve(false);
        assert!(!command.join().unwrap());
    }

    #[test]
    fn approval_gate_blocks_then_resolves() {
        let gate = Arc::new(ApprovalGate::default());
        let g2 = gate.clone();
        let worker = std::thread::spawn(move || g2.request("write /tmp/x"));
        // Give the worker a moment to block on the request.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(gate.has_pending().is_some());
        assert!(gate.resolve(true));
        assert!(worker.join().unwrap());
    }

    #[test]
    fn session_allow_approves_without_asking() {
        let gate = ApprovalGate::default();
        gate.set_mode(PermissionMode::Auto);
        assert!(gate.request("run bash \"rm -rf /tmp/x\""));
        assert!(gate.has_pending().is_none());
    }

    #[test]
    fn always_allowed_command_word_skips_gate() {
        let gate = Arc::new(ApprovalGate::default());
        let decider = GateDecider {
            gate: gate.clone(),
            allowed_commands: Arc::new(std::sync::Mutex::new(
                ["cargo".to_string()].into_iter().collect(),
            )),
            denied_commands: vec!["cargo publish".into()],
            sandbox: true,
        };
        // Only what would be asked about is tried first, as the mode allows.
        assert_eq!(decider.sandbox("make"), Some(SandboxAccess::ReadOnly));
        for command in ["cargo build", "cargo publish", "git status"] {
            assert_eq!(decider.sandbox(command), None, "{command}");
        }
        gate.set_mode(PermissionMode::AcceptEdits);
        assert_eq!(decider.sandbox("make"), Some(SandboxAccess::WriteProject));
        // Denied wins, also when nothing needs approval.
        gate.set_mode(PermissionMode::Auto);
        for command in ["cargo publish", "cd x && cargo publish"] {
            assert!(!decider.decide_bash(command), "{command}");
        }
        gate.set_mode(PermissionMode::Ask);
        // No resolver thread: a gate hit would block forever, so returning at
        // all proves the allowlist short-circuited.
        assert!(harxes_core_domain::ports::PermissionDecider::decide_bash(
            &decider,
            "cargo build"
        ));
        // A different command still goes through the gate.
        let worker = std::thread::spawn(move || {
            harxes_core_domain::ports::PermissionDecider::decide_bash(&decider, "rm -rf /")
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(gate.pending_command_word().as_deref(), Some("rm"));
        gate.resolve(false);
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn decider_bridges_to_gate() {
        let gate = Arc::new(ApprovalGate::default());
        let decider = GateDecider::new(gate.clone());
        let g2 = gate.clone();
        let worker = std::thread::spawn(move || decider.decide_bash("rm -rf /"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        g2.resolve(false);
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn write_decider_includes_diff_preview() {
        let gate = Arc::new(ApprovalGate::default());
        let decider = GateDecider::new(gate.clone());
        let worker = std::thread::spawn(move || {
            decider.decide_write_with_preview("src/lib.rs", "-old\n+new")
        });

        std::thread::sleep(std::time::Duration::from_millis(100));
        let preview = gate.has_pending().unwrap();
        assert!(preview.contains("src/lib.rs"));
        assert!(preview.contains("-old"));
        assert!(preview.contains("+new"));
        assert!(gate.resolve(true));
        assert!(worker.join().unwrap());
    }

    #[test]
    fn concurrent_approvals_resolve_the_matching_request() {
        let gate = Arc::new(ApprovalGate::default());
        let first_gate = gate.clone();
        let first = std::thread::spawn(move || first_gate.request("first change"));
        std::thread::sleep(std::time::Duration::from_millis(50));

        let second_gate = gate.clone();
        let second = std::thread::spawn(move || second_gate.request("second change"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(gate.has_pending().as_deref(), Some("second change"));

        // By id, the older one can be answered while a newer one waits.
        let oldest = gate.next_pending().unwrap();
        assert_eq!(oldest.description, "first change");
        assert!(gate.is_waiting(oldest.id));
        assert!(!gate.answer(99, true));

        assert!(gate.resolve(true));
        assert!(second.join().unwrap());
        assert_eq!(gate.has_pending().as_deref(), Some("first change"));

        assert!(gate.answer(oldest.id, false));
        assert!(!gate.answer(oldest.id, true));
        assert!(!first.join().unwrap());
        assert!(gate.has_pending().is_none());
    }
}
