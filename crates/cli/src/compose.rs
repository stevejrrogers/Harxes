//! Composition root: wires infrastructure adapters into application ports,
//! resolving providers from both the static registry and on-disk config so
//! custom/OpenAI-compatible endpoints (e.g. LiteLLM proxy) are supported.

use std::sync::Arc;

use harxes_app::ports::AgentPort;
use harxes_app::services::provider_registry::{ProviderDescriptor, ProviderRegistry};
use harxes_app::usecases::agent_loop::{AgentLoop, LoopLimits};
use harxes_core_domain::ports::ProviderConfig;
use harxes_core_domain::ports::{ConfigStorePort, LlmPort, SecretsVaultPort, SessionStorePort};
use harxes_infra_auth::EnvSecretsVault;
use harxes_infra_fs::{HostFileSystem, WorkspaceFileSystem};
use harxes_infra_llm::providers::{anthropic::AnthropicClient, openai::OpenAiClient};
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};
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

/// Default AGENTS.md content, written only when the project has none.
/// AGENTS.md is the cross-agent instruction file (Claude Code, opencode,
/// cursor, codex all auto-load it into context).
const AGENTS_MD_TEMPLATE: &str = r#"# Project agent guide

This file is read automatically by AI coding agents (Harxes, Claude Code,
opencode, cursor, codex) to learn how to work in this project.

## Conventions
- Prefer the language and frameworks already used in this repository.
- Keep changes minimal and focused; do not touch unrelated code.
- Add or update tests for any behavior you change.

## Commands
- Build:  cargo build --release
- Test:   cargo test --workspace
- Lint:   cargo clippy --all-targets
"#;

/// Seed content for shared workspace memory (.harxes/agents/NOTES.md).
const NOTES_TEMPLATE: &str = r#"# Shared agent memory

This file is shared across sessions. Use /remember to add notes that any
future session of Harxes (or another agent) should know about this project.
"#;

/// Create the standard agent-scoped project structure, shared with other
/// agents (Claude Code, opencode, cursor, codex all auto-read AGENTS.md).
/// Idempotent: existing files are never overwritten.
pub fn ensure_project_scaffold() {
    use std::path::PathBuf;
    // AGENTS.md lives at the project root (cwd), shared across all agents.
    let agents_md = PathBuf::from("AGENTS.md");
    if !agents_md.exists() {
        let _ = std::fs::write(&agents_md, AGENTS_MD_TEMPLATE);
    }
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

/// MCP server config: project-local `.harxes/mcp.json` wins over the global
/// `~/.harxes/mcp.json`. One loader for every provider path.
pub fn load_mcp_config() -> Option<harxes_infra_mcp::McpConfig> {
    let project = std::path::Path::new(".harxes").join("mcp.json");
    let global = std::path::Path::new(&default_config_dir()).join("mcp.json");
    harxes_infra_mcp::load_config(&project).or_else(|| harxes_infra_mcp::load_config(&global))
}

pub fn build_llm(rp: &ResolvedProvider) -> Result<Arc<dyn LlmPort>, String> {
    let vault = EnvSecretsVault;
    match rp {
        ResolvedProvider::Native(d) => {
            if d.id == "copilot" {
                return Err("GitHub Copilot uses the official Copilot SDK agent.".into());
            }
            let key = vault
                .get_secret(d.api_key_env_var)
                .ok_or_else(|| format!("missing API key env var {}", d.api_key_env_var))?;
            match d.id {
                "anthropic" => Ok(Arc::new(AnthropicClient::new(d.base_url, key))),
                _ => Ok(Arc::new(OpenAiClient::new(d.base_url, key))),
            }
        }
        ResolvedProvider::Custom(c) => {
            let key = vault.get_secret(&c.api_key_env).unwrap_or_default();
            // A native provider overridden with --base-url keeps its own wire
            // protocol: Anthropic speaks Anthropic even on a custom URL.
            if c.id == "anthropic" {
                return Ok(Arc::new(AnthropicClient::new(c.base_url.clone(), key)));
            }
            // Any OpenAI-compatible endpoint (LiteLLM proxy, local model server).
            Ok(Arc::new(OpenAiClient::new(c.base_url.clone(), key)))
        }
    }
}

/// Default provider id when none is given.
pub fn default_provider_id() -> String {
    let store = JsonConfigStore::new(default_config_dir());
    store
        .load()
        .active_provider
        .unwrap_or_else(|| "anthropic".to_string())
}

/// Result of assembly: a wired agent (as an abstraction) plus provider info.
pub struct Wiring {
    pub agent: Arc<dyn AgentPort>,
    pub provider_id: String,
    pub limits: LoopLimits,
    /// Live view of tools currently executing (shared with the TUI).
    pub active_tools: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// Interactive approval gate for dangerous operations.
    pub approval_gate: Arc<ApprovalGate>,
    /// Permission decider behind the gate (carries the "always allow" list).
    pub decider: Arc<GateDecider>,
}

/// Assemble a fully-wired agent for the given (optional) provider id. The CLI
/// receives the agent through the [`AgentPort`] abstraction, not a concrete type.
pub fn assemble(cli_provider: Option<&str>, cli_base_url: Option<&str>) -> Result<Wiring, String> {
    assemble_with_workspace(cli_provider, cli_base_url, None, true, false)
}

/// Assemble an agent with optional workspace scoping and tool permissions.
pub fn assemble_with_workspace(
    cli_provider: Option<&str>,
    cli_base_url: Option<&str>,
    workspace: Option<&std::path::Path>,
    tools_enabled: bool,
    require_bash_approval: bool,
) -> Result<Wiring, String> {
    let pid = match cli_provider {
        Some(p) => p.to_string(),
        None => default_provider_id(),
    };
    let mut rp = resolve_provider(&pid)?;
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
        let agent: Arc<dyn AgentPort> = Arc::new(crate::copilot::CopilotAgent::new(
            token,
            workspace,
            approval_gate.clone(),
            decider.clone(),
        ));
        return Ok(Wiring {
            agent,
            provider_id: pid,
            limits: LoopLimits::default(),
            active_tools,
            approval_gate,
            decider,
        });
    }
    if let Some(url) = cli_base_url {
        rp = override_url(rp, url);
    }
    let llm = build_llm(&rp)?;
    let shell = Arc::new(TokioCommandShell::new(120));
    let fsys: Arc<dyn harxes_core_domain::ports::FileSystemPort> = match workspace {
        Some(path) => Arc::new(WorkspaceFileSystem::new(path).map_err(|error| error.to_string())?),
        None => Arc::new(HostFileSystem),
    };
    let active_tools: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observer = crate::ui::LiveToolObserver {
        active: active_tools.clone(),
    };
    let approval_gate = Arc::new(ApprovalGate::default());
    let decider = Arc::new(GateDecider::new(approval_gate.clone()));
    let config = JsonConfigStore::new(default_config_dir()).load();
    let mut agent_loop = AgentLoop::new(llm, shell, fsys)
        .with_working_directory(workspace.unwrap_or_else(|| std::path::Path::new(".")))
        .with_tools_enabled(tools_enabled)
        .with_bash_approval(require_bash_approval)
        .with_write_approval(tools_enabled)
        .with_tool_hooks(config.pre_tool_hook.clone(), config.post_tool_hook.clone());
    // MCP servers: ~/.harxes/mcp.json (and a project-local .harxes/mcp.json wins).
    if let Some(cfg) = load_mcp_config() {
        if !cfg.servers.is_empty() {
            let backend = harxes_infra_mcp::McpBackend::connect(cfg);
            agent_loop = agent_loop.with_tool_backend(Arc::new(backend));
        }
    }
    let agent: Arc<dyn AgentPort> = Arc::new(
        AgentLoop::with_session(
            agent_loop,
            Arc::new(JsonSessionStore::new(default_config_dir())) as Arc<dyn SessionStorePort>,
            pid.clone(),
        )
        .with_decider(decider.clone())
        .with_observer(Arc::new(observer)),
    );
    Ok(Wiring {
        agent,
        provider_id: pid.clone(),
        limits: LoopLimits::default(),
        active_tools,
        approval_gate,
        decider,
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
    load_custom_providers()
        .into_iter()
        .map(|r| r.id().to_string())
        .collect()
}

/// Interactive approval gate: blocks an operation until the TUI user replies.
#[derive(Debug, Default)]
pub struct ApprovalGate {
    inner: std::sync::Mutex<Vec<Request>>,
    wake: std::sync::Condvar,
    next_id: std::sync::atomic::AtomicU64,
    /// "Allow for this session": every later request is approved silently.
    session_allow: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Default)]
struct Request {
    id: u64,
    description: String,
    /// First token of the shell command, when the request is a bash run.
    /// Lets the UI offer "always allow this command" persistence.
    command_word: Option<String>,
    allowed: Option<bool>,
}

impl ApprovalGate {
    /// Request approval for `description`; blocks the caller thread until a
    /// decision is made (or auto-denies if the process is shutting down).
    pub fn request(&self, description: &str) -> bool {
        self.request_with_command(description, None)
    }

    /// Like [`Self::request`], carrying the shell command word so the UI can
    /// offer to allow that command permanently.
    pub fn request_with_command(&self, description: &str, command_word: Option<String>) -> bool {
        if self.session_allow.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut q = self.inner.lock().unwrap();
        q.push(Request {
            id,
            description: description.to_string(),
            command_word,
            allowed: None,
        });
        loop {
            let index = q
                .iter()
                .position(|request| request.id == id)
                .expect("approval request remains queued until its caller consumes it");
            if let Some(allowed) = q[index].allowed {
                q.remove(index);
                return allowed;
            }
            q = self.wake.wait(q).unwrap();
        }
    }

    /// Approve everything for the rest of this session.
    pub fn allow_session(&self) {
        self.session_allow
            .store(true, std::sync::atomic::Ordering::Relaxed);
        // Approve everything already waiting, not only future requests.
        let mut q = self.inner.lock().unwrap();
        for r in q.iter_mut() {
            if r.allowed.is_none() {
                r.allowed = Some(true);
            }
        }
        self.wake.notify_all();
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
}

impl GateDecider {
    pub fn new(gate: Arc<ApprovalGate>) -> Self {
        let allowed = JsonConfigStore::new(default_config_dir())
            .load()
            .allowed_commands
            .into_iter()
            .collect();
        Self {
            gate,
            allowed_commands: Arc::new(std::sync::Mutex::new(allowed)),
        }
    }
}

/// First word of a shell command — the unit the "always allow" list works on.
/// First word of a command, used for the always-allow list. Returns None for
/// compound commands (`;`, `&&`, pipes, substitution, redirects, newlines):
/// "always allow ls" must never auto-approve `ls && rm -rf ~`.
pub fn command_word(command: &str) -> Option<String> {
    if command
        .chars()
        .any(|c| matches!(c, ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>' | '\n'))
    {
        return None;
    }
    command.split_whitespace().next().map(str::to_string)
}

impl harxes_core_domain::ports::PermissionDecider for GateDecider {
    fn decide_write(&self, path: &str) -> bool {
        self.gate.request(&format!("write {path}"))
    }
    fn decide_write_with_preview(&self, path: &str, preview: &str) -> bool {
        self.gate
            .request(&format!("Review proposed change to {path}:\n{preview}"))
    }
    fn decide_bash(&self, command: &str) -> bool {
        let word = command_word(command);
        if let Some(w) = &word {
            if self.allowed_commands.lock().unwrap().contains(w) {
                return true;
            }
        }
        self.gate
            .request_with_command(&format!("run bash \"{command}\""), word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::ports::PermissionDecider;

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
        gate.allow_session();
        assert!(gate.request("run bash \"rm -rf /tmp/x\""));
        assert!(gate.has_pending().is_none());
    }

    #[test]
    fn always_allowed_command_word_skips_gate() {
        let gate = Arc::new(ApprovalGate::default());
        let decider = GateDecider {
            gate: gate.clone(),
            allowed_commands: Arc::new(std::sync::Mutex::new(
                ["ls".to_string()].into_iter().collect(),
            )),
        };
        // No resolver thread: a gate hit would block forever, so returning at
        // all proves the allowlist short-circuited.
        assert!(harxes_core_domain::ports::PermissionDecider::decide_bash(
            &decider, "ls -la src"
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

        assert!(gate.resolve(true));
        assert!(second.join().unwrap());
        assert_eq!(gate.has_pending().as_deref(), Some("first change"));

        assert!(gate.resolve(false));
        assert!(!first.join().unwrap());
        assert!(gate.has_pending().is_none());
    }
}
