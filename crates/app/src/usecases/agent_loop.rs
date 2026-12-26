//! Multi-turn agent loop orchestrating repeated LLM turns, executing requested
//! tool calls (bash/read/write) and feeding results back until it stops.

use harxes_core_domain::ports::AgentKind;
use std::path::PathBuf;
use std::sync::Arc;

use harxes_core_domain::domain::value_objects::{Message, ProviderId, Role, ToolCall};
use harxes_core_domain::ports::{FileSystemPort, LlmError, LlmPort, TextDeltaSink};

/// Guardrail configuration for the agent loop.
#[derive(Debug, Clone)]
pub struct LoopLimits {
    pub max_iterations: usize,
    pub max_total_tokens: u64,
    /// Per-call transcript cap used by the context manager to trim older turns.
    pub context_window_tokens: u64,
    /// Optional cost/token caps for this run (session budget minus spend).
    pub budget: harxes_core_domain::domain::value_objects::TokenBudget,
}

impl Default for LoopLimits {
    fn default() -> Self {
        Self {
            // Real tasks need many steps. These only stop a runaway loop; the
            // user's own cap is `budget`.
            max_iterations: 200,
            max_total_tokens: 5_000_000,
            context_window_tokens: 96_000,
            budget: Default::default(),
        }
    }
}

/// Outcome of an agent run.
#[derive(Debug, Clone)]
pub struct LoopOutcome {
    pub final_text: String,
    pub iterations: usize,
    pub usage_total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// At list prices, when the provider reports enough to tell.
    pub cost_usd: Option<f64>,
    /// Prompt size of the last model call: how full the context is now.
    pub context_tokens: u64,
    /// Context limit reported by the provider, when it reports one.
    pub context_window: Option<u64>,
    pub truncated_by_guardrail: bool,
    /// Set when the loop stopped because a budget cap was spent.
    pub stopped_by_budget: Option<String>,
    /// Something the user should know about this run, such as a budget running
    /// low or another model taking over.
    pub notice: Option<String>,
}

/// Application service driving the tool-calling agent loop.
/// Whether an LLM error is worth retrying.
fn is_transient(e: &LlmError) -> bool {
    match e {
        LlmError::Timeout | LlmError::RateLimited { .. } => true,
        LlmError::Http { status } => *status >= 500 || *status == 429,
        LlmError::Auth { .. } => false,
        // Transport-level failures arrive as free text; match conservatively.
        LlmError::Request(msg) => {
            let m = msg.to_ascii_lowercase();
            m.contains("timed out") || m.contains("timeout") || m.contains("connection")
        }
    }
}

/// Seconds to wait before trying again, or None to give up. A limit on
/// requests passes with time, so it is given more chances than other failures.
fn retry_delay_secs(e: &LlmError, attempt: u32) -> Option<u64> {
    const LONGEST_WAIT: u64 = 120;
    let limited = matches!(
        e,
        LlmError::RateLimited { .. } | LlmError::Http { status: 429 }
    );
    if !is_transient(e) || attempt > if limited { 5 } else { 2 } {
        return None;
    }
    match e {
        LlmError::RateLimited {
            retry_after: Some(seconds),
        } => (*seconds <= LONGEST_WAIT).then_some((*seconds).max(1)),
        _ => Some(1 << attempt),
    }
}

/// Wait without holding the worker thread, so stopping the turn takes effect
/// at once. This layer has no async runtime to borrow a timer from.
async fn pause(seconds: u64) {
    let (done, waiting) = futures_util::future::abortable(std::future::pending::<()>());
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        waiting.abort();
    });
    let _ = done.await;
}

/// What a step gives back to the model.
struct ToolOutput {
    text: String,
    images: Vec<harxes_core_domain::domain::value_objects::ImageRef>,
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }
}

/// Shared between a parent loop and its subagents: child token usage drains
/// back to the parent, and the parent's remaining budget caps every child.
#[derive(Default)]
struct SubShared {
    input_tokens: std::sync::atomic::AtomicU64,
    output_tokens: std::sync::atomic::AtomicU64,
    remaining_budget: std::sync::Mutex<harxes_core_domain::domain::value_objects::TokenBudget>,
    cost_usd: std::sync::Mutex<f64>,
}

pub struct AgentLoop {
    llm: Arc<dyn LlmPort>,
    shell: Arc<dyn harxes_core_domain::ports::ShellPort>,
    fsys: Arc<dyn FileSystemPort>,
    policy: Option<harxes_core_domain::domain::value_objects::PermissionPolicy>,
    decider: Option<Arc<dyn harxes_core_domain::ports::PermissionDecider>>,
    session: Option<(Arc<dyn harxes_core_domain::ports::SessionStorePort>, String)>,
    observer: Option<Arc<dyn harxes_core_domain::ports::ToolObserver>>,
    working_directory: PathBuf,
    tools_enabled: bool,
    require_bash_approval: bool,
    require_write_approval: bool,
    fallback_models: Vec<String>,
    images: Option<Arc<dyn harxes_core_domain::ports::ImageStorePort>>,
    backends: Vec<Arc<dyn harxes_core_domain::ports::ToolBackendPort>>,
    hooks: Option<crate::services::hooks::ToolHooks>,
    /// Kinds of subagents the model can choose.
    kinds: Vec<AgentKind>,
    /// The only tools it has, for a subagent limited to some.
    only: Option<Vec<String>>,
    /// Subagent nesting depth: 0 = top-level; subagents may not spawn more.
    depth: u8,
    sub_shared: Arc<SubShared>,
}

impl AgentLoop {
    pub fn new(
        llm: Arc<dyn LlmPort>,
        shell: Arc<dyn harxes_core_domain::ports::ShellPort>,
        fsys: Arc<dyn FileSystemPort>,
    ) -> Self {
        Self {
            llm,
            shell,
            fsys,
            policy: None,
            decider: None,
            session: None,
            observer: None,
            working_directory: PathBuf::from("."),
            tools_enabled: true,
            require_bash_approval: false,
            require_write_approval: false,
            fallback_models: Vec::new(),
            images: None,
            backends: Vec::new(),
            hooks: None,
            kinds: Vec::new(),
            only: None,
            depth: 0,
            sub_shared: Arc::new(SubShared::default()),
        }
    }

    pub fn with_working_directory(mut self, path: impl Into<PathBuf>) -> Self {
        self.working_directory = path.into();
        self
    }

    pub fn with_tools_enabled(mut self, enabled: bool) -> Self {
        self.tools_enabled = enabled;
        self
    }

    pub fn with_bash_approval(mut self, required: bool) -> Self {
        self.require_bash_approval = required;
        self
    }

    pub fn with_write_approval(mut self, required: bool) -> Self {
        self.require_write_approval = required;
        self
    }

    /// Attach a file-permission policy gating mutating tool operations.
    pub fn with_policy(
        mut self,
        p: harxes_core_domain::domain::value_objects::PermissionPolicy,
    ) -> Self {
        self.policy = Some(p);
        self
    }

    /// Attach an interactive decider for operations not covered by the policy.
    pub fn with_decider(
        mut self,
        d: Arc<dyn harxes_core_domain::ports::PermissionDecider>,
    ) -> Self {
        self.decider = Some(d);
        self
    }

    /// Attach a session store so transcripts are persisted on completion.
    pub fn with_session(
        mut self,
        store: Arc<dyn harxes_core_domain::ports::SessionStorePort>,
        id: impl Into<String>,
    ) -> Self {
        self.session = Some((store, id.into()));
        self
    }

    /// Attach an observer for live tool-execution feedback.
    pub fn with_observer(mut self, o: Arc<dyn harxes_core_domain::ports::ToolObserver>) -> Self {
        self.observer = Some(o);
        self
    }

    /// Where images returned by tools are kept. Without it they are left out.
    pub fn with_image_store(
        mut self,
        images: Arc<dyn harxes_core_domain::ports::ImageStorePort>,
    ) -> Self {
        self.images = Some(images);
        self
    }

    /// Models to try, in order, when the chosen one keeps failing.
    pub fn with_fallback_models(mut self, models: Vec<String>) -> Self {
        self.fallback_models = models;
        self
    }

    /// Add an external tool backend (e.g. MCP servers, the web).
    pub fn with_tool_backend(
        mut self,
        backend: Arc<dyn harxes_core_domain::ports::ToolBackendPort>,
    ) -> Self {
        self.backends.push(backend);
        self
    }

    /// Shell hooks around every tool call: `pre` blocks the call on non-zero
    /// exit; `post` is informational.
    pub fn with_tool_hooks(mut self, hooks: harxes_core_domain::ports::HooksConfig) -> Self {
        let directory = self.working_directory.clone();
        let shell = self.shell.clone();
        self.hooks = Some(crate::services::hooks::ToolHooks::new(
            shell, directory, hooks,
        ));
        self
    }

    fn tool_specs(&self) -> Vec<harxes_core_domain::domain::value_objects::ToolSpec> {
        let mut specs = harxes_core_domain::domain::services::tool_protocol::all_tool_specs();
        if self.depth > 0 {
            specs.retain(|s| s.id != "Agent");
        }
        for backend in &self.backends {
            // Never let an external tool shadow a built-in name.
            specs.extend(backend.tool_specs().into_iter().filter(|s| {
                harxes_core_domain::domain::services::tool_protocol::ToolId::parse(&s.id).is_none()
            }));
        }
        if let Some(agent) = specs.iter_mut().find(|spec| spec.id == "Agent") {
            if !self.kinds.is_empty() {
                let about = |kind: &AgentKind| format!("\n- {}: {}", kind.name, kind.description);
                let list: String = self.kinds.iter().map(about).collect();
                agent
                    .description
                    .push_str(&format!(" Pass `agent` for one made for the job:{list}"));
                agent.parameters["properties"]["agent"] = serde_json::json!({ "type": "string", "description": "Name from the list; leave out for a general one." });
            }
        }
        specs.retain(|spec| self.has_tool(&spec.id));
        specs
    }

    pub fn with_agent_kinds(mut self, kinds: Vec<AgentKind>) -> Self {
        self.kinds = kinds;
        self
    }

    /// Whether a subagent limited to some tools has this one.
    fn has_tool(&self, name: &str) -> bool {
        use crate::services::patterns::covers_tool;
        let only = self.only.as_ref();
        only.is_none_or(|only| only.iter().any(|one| covers_tool(one, name)))
    }

    /// Run an isolated subagent on `prompt` with the same tools (minus Agent)
    /// and permission gating; only its final text returns to the parent.
    async fn run_subagent(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        description: &str,
        prompt: &str,
        kind: Option<&str>,
    ) -> String {
        if self.depth >= 1 {
            return "subagents cannot spawn further subagents".to_string();
        }
        let known = kind.map(|name| self.kinds.iter().find(|one| one.name == name).ok_or(name));
        let kind = match known.transpose() {
            Ok(kind) => kind,
            Err(name) => return format!("there is no agent called {name}"),
        };
        let sub = AgentLoop {
            llm: self.llm.clone(),
            shell: self.shell.clone(),
            fsys: self.fsys.clone(),
            policy: self.policy.clone(),
            decider: self.decider.clone(),
            session: None,
            observer: self.observer.clone(),
            working_directory: self.working_directory.clone(),
            tools_enabled: self.tools_enabled,
            require_bash_approval: self.require_bash_approval,
            require_write_approval: self.require_write_approval,
            fallback_models: self.fallback_models.clone(),
            images: self.images.clone(),
            backends: self.backends.clone(),
            hooks: self.hooks.clone(),
            kinds: Vec::new(),
            only: kind.and_then(|kind| kind.tools.clone()),
            depth: self.depth + 1,
            sub_shared: Arc::new(SubShared::default()),
        };
        let transcript = vec![
            Message::new(
                Role::System,
                format!(
                    "You are a Harxes subagent working on one task: {description}. \
                     Complete it with your tools and reply with a final report only — \
                     the caller sees nothing but your last message.{}",
                    kind.map_or(String::new(), |kind| format!("\n\n{}", kind.instructions))
                ),
            ),
            Message::new(Role::User, prompt.to_string()),
        ];
        // Children spend from the parent's remaining budget, and their usage
        // drains back into the parent's totals.
        let budget = self
            .sub_shared
            .remaining_budget
            .lock()
            .map(|b| b.clone())
            .unwrap_or_default();
        let limits = LoopLimits {
            // One made for a job may have many steps to follow.
            max_iterations: if kind.is_some() { 40 } else { 10 },
            budget,
            ..Default::default()
        };
        let run = Box::pin(sub.run_loop(provider_id, model_id, transcript, &limits, None));
        match run.await {
            Ok((outcome, _)) => {
                use std::sync::atomic::Ordering;
                self.sub_shared
                    .input_tokens
                    .fetch_add(outcome.input_tokens, Ordering::Relaxed);
                self.sub_shared
                    .output_tokens
                    .fetch_add(outcome.output_tokens, Ordering::Relaxed);
                if let Ok(mut spent) = self.sub_shared.cost_usd.lock() {
                    *spent += outcome.cost_usd.unwrap_or_default();
                }
                outcome.final_text
            }
            Err(e) => format!("subagent failed: {e}"),
        }
    }

    async fn execute_call(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        call: &ToolCall,
    ) -> ToolOutput {
        use harxes_core_domain::domain::services::tool_protocol::{parse_args, ParsedArgs, ToolId};
        if let Some(obs) = &self.observer {
            obs.on_tool_start(
                call.name.as_str(),
                &Self::preview(call.arguments.as_str(), 80),
            );
        }
        if !self.has_tool(&call.name) {
            return format!("this agent does not have the tool {}", call.name).into();
        }
        if let Some(hooks) = &self.hooks {
            if let Some(blocked) = hooks.before(&call.name, &call.arguments).await {
                if let Some(obs) = &self.observer {
                    obs.on_tool_result(call.name.as_str(), &Self::preview(&blocked, 100));
                }
                return blocked.into();
            }
        }
        let is_builtin =
            harxes_core_domain::domain::services::tool_protocol::ToolId::parse(call.name.as_str())
                .is_some();
        if !is_builtin {
            if let Some(backend) = self.backends.iter().find(|b| b.owns(&call.name)) {
                let mut result = self.call_backend(backend.as_ref(), call).await;
                self.add_hook_output(call, &mut result).await;
                if let Some(obs) = &self.observer {
                    obs.on_tool_result(call.name.as_str(), &Self::preview(&result.text, 100));
                }
                return result;
            }
        }
        let mut images = Vec::new();
        let text = match ToolId::parse(call.name.as_str()) {
            Some(tool) => match parse_args(tool, &call.arguments) {
                ParsedArgs::Bash {
                    command,
                    unrestricted,
                } => self.run_bash(&command, unrestricted).await,
                ParsedArgs::Read {
                    path,
                    offset,
                    limit,
                } => {
                    if crate::services::listing::is_image(&path) {
                        let output = self.read_image(&path).await;
                        images = output.images;
                        output.text
                    } else {
                        self.read_file(&path, offset, limit).await
                    }
                }
                ParsedArgs::Write { path, content } => self.write_file_parts(&path, &content).await,
                ParsedArgs::Search {
                    query,
                    path,
                    max_results,
                } => {
                    self.search_files(&query, path.as_deref(), max_results)
                        .await
                }
                ParsedArgs::Glob { pattern } => match self.fsys.find_files(&pattern).await {
                    Ok(list) => crate::services::listing::file_list(list),
                    Err(error) => format!("glob error: {error}"),
                },
                ParsedArgs::Edit {
                    path,
                    old_string,
                    new_string,
                } => self.edit_file(&path, &old_string, &new_string).await,
                ParsedArgs::Agent {
                    description,
                    prompt,
                    kind,
                } => {
                    let kind = kind.as_deref();
                    self.run_subagent(provider_id, model_id, &description, &prompt, kind)
                        .await
                }
                ParsedArgs::Todo { .. } => "Checklist updated.".to_string(),
                ParsedArgs::Invalid { reason } => format!("invalid arguments: {reason}"),
            },
            None => format!("unknown tool '{}'", call.name),
        };
        let mut result = ToolOutput { text, images };
        self.add_hook_output(call, &mut result).await;
        if let Some(obs) = &self.observer {
            obs.on_tool_result(call.name.as_str(), &Self::preview(&result.text, 100));
        }
        result
    }

    async fn add_hook_output(&self, call: &ToolCall, result: &mut ToolOutput) {
        let Some(hooks) = &self.hooks else {
            return;
        };
        if let Some(output) = hooks.after(&call.name, &call.arguments).await {
            result.text.push('\n');
            result.text.push_str(&output);
        }
    }

    /// Report a finished step. A subagent's steps stay private to it.
    fn publish(&self, message: &Message) {
        if self.depth == 0 {
            if let Some(observer) = &self.observer {
                observer.on_message(message);
            }
        }
    }

    fn preview(raw: &str, max: usize) -> String {
        let mut a = raw.chars().take(max).collect::<String>();
        if raw.len() > max {
            a.push_str("...");
        }
        a.replace('\n', " ")
    }

    async fn run_bash(&self, cmd: &str, unrestricted: bool) -> String {
        use crate::services::commands;
        let folder = self.working_directory.to_string_lossy();
        if self.require_bash_approval || Self::is_dangerous(cmd) {
            let decider = self.decider.as_deref();
            commands::run(&*self.shell, decider, &folder, cmd, unrestricted).await
        } else {
            commands::run_freely(&*self.shell, &folder, cmd).await
        }
    }

    /// Heuristic: commands that can irreversibly destroy state. Every
    /// segment of a compound command is checked, with `sudo`/`env` prefixes
    /// stripped, so `echo ok; rm -rf x` and `cd / && sudo rm ...` are caught.
    fn is_dangerous(cmd: &str) -> bool {
        const DANGER_PREFIXES: [&str; 7] = [
            "rm -rf",
            "rm -fr",
            "rm -r --no-preserve-root",
            "sudo ",
            "mkfs.",
            ":(){ :|:& };:",
            "dd if=",
        ];
        cmd.split(['\n', ';', '|'])
            .flat_map(|part| part.split("&&"))
            .flat_map(|part| part.split("||"))
            .map(|part| {
                let mut c = part.trim_start();
                loop {
                    if let Some(rest) = c.strip_prefix("sudo ") {
                        c = rest.trim_start();
                    } else if let Some(rest) = c.strip_prefix("env ") {
                        c = rest.trim_start();
                    } else {
                        break;
                    }
                }
                c
            })
            .any(|c| DANGER_PREFIXES.iter().any(|p| c.starts_with(p)) || c.starts_with("rm "))
    }

    async fn read_file(&self, path: &str, offset: usize, limit: usize) -> String {
        let content = match self.fsys.read(path.trim()).await {
            Ok(content) => content,
            Err(e) => return format!("read error {e}"),
        };
        let content = crate::services::notebook::shown(path, content);
        crate::services::listing::file_part(content, offset, limit)
    }

    /// Run an external tool once the user allows it.
    async fn call_backend(
        &self,
        backend: &dyn harxes_core_domain::ports::ToolBackendPort,
        call: &ToolCall,
    ) -> ToolOutput {
        if let Some(approval) = backend.approval(&call.name, &call.arguments) {
            match &self.decider {
                Some(decider) if decider.decide_tool(&approval) => {}
                Some(_) => {
                    return format!("permission denied: {} was not approved", call.name).into()
                }
                None => {
                    return format!(
                        "permission required: {} needs approval but no approver is attached",
                        call.name
                    )
                    .into()
                }
            }
        }
        let reply = backend.call_tool(&call.name, &call.arguments).await;
        self.keep_images(reply)
    }

    async fn read_image(&self, path: &str) -> ToolOutput {
        match self.fsys.read_bytes(path.trim()).await {
            Ok(bytes) => self.keep_images(harxes_core_domain::ports::ToolReply {
                text: String::new(),
                images: vec![bytes],
            }),
            Err(error) => format!("read error {error}").into(),
        }
    }

    /// Save the images a tool returned, noting in its text how that went.
    fn keep_images(&self, reply: harxes_core_domain::ports::ToolReply) -> ToolOutput {
        let mut output = ToolOutput::from(reply.text);
        for bytes in reply.images {
            let stored = match &self.images {
                Some(store) => store.store(&bytes),
                None => Err("images are not supported here".into()),
            };
            let note = match stored {
                Ok(image) => {
                    output.images.push(image);
                    "[image attached]".to_string()
                }
                Err(error) if output.text.is_empty() => format!("read error: {error}"),
                Err(error) => format!("[image left out: {error}]"),
            };
            if !output.text.is_empty() {
                output.text.push('\n');
            }
            output.text.push_str(&note);
        }
        output
    }

    async fn write_file_parts(&self, path: &str, content: &str) -> String {
        let path = path.trim();
        if path.is_empty() {
            return "write error: empty path".to_string();
        }
        let original = match self.read_optional_file(path).await {
            Ok(original) => original,
            Err(error) => return format!("write error: {error}"),
        };
        let content = crate::services::notebook::written(path, original.as_deref(), content);
        let content = match content {
            Ok(content) => content.into_owned(),
            Err(error) => return format!("write error: {error}"),
        };
        self.write_candidate(path, original, content, "write").await
    }

    async fn search_files(&self, query: &str, path: Option<&str>, max_results: usize) -> String {
        match self.fsys.search_text(query, path, max_results).await {
            Ok(result) if result.matches.is_empty() => {
                if result.truncated {
                    "No matches found before the search limit was reached; narrow the search path."
                        .into()
                } else {
                    "No matches found.".into()
                }
            }
            Ok(result) => {
                let mut output = result
                    .matches
                    .into_iter()
                    .map(|found| format!("{}:{}: {}", found.path, found.line_number, found.line))
                    .collect::<Vec<_>>()
                    .join("\n");
                if result.truncated {
                    output.push_str(
                        "\nSearch was incomplete or reached its result limit; narrow the query or path for more.",
                    );
                }
                output
            }
            Err(error) => format!("search error: {error}"),
        }
    }

    async fn edit_file(&self, path: &str, old: &str, new: &str) -> String {
        let path = path.trim();
        if path.is_empty() {
            return "edit error: empty path".into();
        }
        let original = match self.read_optional_file(path).await {
            Ok(Some(original)) => original,
            Ok(None) => return format!("edit error: file not found: {path}"),
            Err(error) => return format!("edit error: {error}"),
        };
        let updated = match crate::services::notebook::patched(path, &original, old, new) {
            Ok(updated) => updated,
            Err(error) => return format!("edit error: {error}"),
        };
        self.write_candidate(path, Some(original), updated, "edit")
            .await
    }

    async fn read_optional_file(
        &self,
        path: &str,
    ) -> Result<Option<String>, harxes_core_domain::ports::FsError> {
        match self.fsys.read(path).await {
            Ok(content) => Ok(Some(content)),
            Err(harxes_core_domain::ports::FsError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn write_candidate(
        &self,
        path: &str,
        original: Option<String>,
        mut updated: String,
        operation: &str,
    ) -> String {
        if let Err(error) = self.fsys.validate_write(path).await {
            return format!("{operation} error: {error}");
        }
        if original.as_deref() == Some(updated.as_str()) {
            return format!("{operation}: no changes for {path}");
        }

        let preview =
            crate::services::file_edit::unified_preview(path, original.as_deref(), &updated);
        use harxes_core_domain::{domain::value_objects::FsOp, ports::Verdict};
        let policy_allows = match &self.policy {
            Some(p) => p.permits(FsOp::Write, path),
            None => true,
        };
        let mut note = String::new();
        if self.require_write_approval || !policy_allows {
            let Some(decider) = &self.decider else {
                return format!(
                    "permission required: {operation} {path} has no approval handler; no changes were made"
                );
            };
            match decider.decide_change(operation, path, &preview) {
                Verdict::Refused => {
                    return format!("permission denied: {operation} of {path} was not approved")
                }
                Verdict::Accepted => {}
                Verdict::Revised(text) => {
                    note = crate::services::file_edit::revision_note(path, &updated, &text);
                    updated = text;
                }
            }
        }

        let current = match self.read_optional_file(path).await {
            Ok(current) => current,
            Err(error) => return format!("{operation} error after approval: {error}"),
        };
        if current != original {
            return format!(
                "{operation} cancelled: {path} changed after the preview; review the new contents and try again"
            );
        }

        match self.fsys.write(path, &updated).await {
            Ok(()) => format!(
                "{operation} applied to {path} ({} bytes){note}",
                updated.len()
            ),
            Err(error) => format!("{operation} error: {error}"),
        }
    }

    /// Shared loop body: drive tool-calling turns over an existing transcript
    /// until a text-only turn or guardrails cut it off. Returns both the outcome
    /// and the final transcript so callers can carry conversation state.
    async fn run_loop(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        mut transcript: Vec<Message>,
        limits: &LoopLimits,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<(LoopOutcome, Vec<Message>), LlmError> {
        let tools = if self.tools_enabled {
            self.tool_specs()
        } else {
            Vec::new()
        };
        let mut iterations = 0usize;
        let mut total_tokens = 0u64;
        let mut total_input = 0u64;
        let mut total_output = 0u64;
        let mut context_tokens = 0u64;
        let mut truncated = false;
        let mut stopped_by_budget: Option<String> = None;
        let mut notice: Option<String> = None;
        let mut model = model_id;
        let mut fallbacks = self
            .fallback_models
            .iter()
            .map(String::as_str)
            .filter(|other| *other != model_id);
        let mut cost = 0f64;
        // A server that gets more than it holds drops the start unnoticed, so
        // room is left for the tools and the reply as well.
        let own_window = self.llm.context_window(model_id).await;
        let room = own_window.map(|window| window.saturating_sub(window / 5 + 3_500).max(1_000));
        let room = room.map_or(limits.context_window_tokens, |room| {
            room.min(limits.context_window_tokens)
        });

        loop {
            if iterations >= limits.max_iterations {
                truncated = true;
                break;
            }
            // Keep the transcript within the per-call window budget.
            // Trim only the view sent to the provider; the real transcript
            // (and what gets persisted/returned) keeps full history.
            use harxes_core_domain::domain::value_objects::{shorten_old_results, trim_to_budget};
            let mut window = transcript.clone();
            shorten_old_results(&mut window);
            let mut window = trim_to_budget(window, room);
            if let Some(note) = steps_left_note(iterations, limits.max_iterations) {
                window.push(Message::new(Role::User, note));
            }
            // Transient provider failures (timeout / rate limit / 5xx) are
            // retried with backoff before giving up.
            let mut attempt = 0u32;
            let mut first_error = None;
            let resp = loop {
                // Count deltas: once partial text reached the UI, a retry
                // would replay it duplicated, so we stop retrying then.
                let streamed = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let result = match &on_delta {
                    Some(on_delta) => {
                        let inner = on_delta.clone();
                        let counter = streamed.clone();
                        let counting: harxes_core_domain::ports::TextDeltaSink =
                            Arc::new(move |text: String| {
                                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                inner(text);
                            });
                        self.llm
                            .generate_stream(provider_id, model, &window, &tools, None, counting)
                            .await
                    }
                    None => {
                        self.llm
                            .generate(provider_id, model, &window, &tools, None)
                            .await
                    }
                };
                let error = match result {
                    Ok(resp) => break resp,
                    Err(error) => error,
                };
                if streamed.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                    return Err(first_error.unwrap_or(error));
                }
                attempt += 1;
                let (note, wait) = if let Some(wait) = retry_delay_secs(&error, attempt) {
                    let reason = match error {
                        LlmError::RateLimited { .. } => "rate limited".to_string(),
                        _ => error.to_string(),
                    };
                    (format!("{reason}, trying again in {wait}s"), wait)
                } else {
                    // Another model does not help with a rejected key.
                    let next = match error {
                        LlmError::Auth { .. } => None,
                        _ => fallbacks.next(),
                    };
                    let Some(next) = next else {
                        return Err(first_error.unwrap_or(error));
                    };
                    let note = format!("{model} failed ({error}), switching to {next}");
                    // The model the user chose explains the failure best.
                    first_error.get_or_insert(error);
                    notice = Some(format!("{model_id} kept failing, so {next} took over."));
                    model = next;
                    attempt = 0;
                    (note, 0)
                };
                if let Some(obs) = &self.observer {
                    obs.on_tool_start("retry", &note);
                }
                if wait > 0 {
                    pause(wait).await;
                }
                if let Some(obs) = &self.observer {
                    obs.on_tool_result("retry", "");
                }
            };
            if !self.tools_enabled && !resp.tool_calls.is_empty() {
                return Err(LlmError::Request(
                    "the provider requested tool use while Chat mode has tools disabled".into(),
                ));
            }
            total_tokens += resp.usage.total_tokens;
            total_input += resp.usage.input_tokens;
            total_output += resp.usage.output_tokens;
            cost += harxes_core_domain::domain::value_objects::usage_cost(model, &resp.usage);
            context_tokens = resp.usage.input_tokens;
            // Cap checks: the response is already paid for, so when the model
            // answered with text only, keep that answer and just mark why we
            // stopped — discard only pending tool work.
            let mut cap_hit = false;
            if total_tokens > limits.max_total_tokens {
                cap_hit = true;
            }
            {
                use harxes_core_domain::domain::value_objects::{check_budget, BudgetVerdict};
                match check_budget(cost, total_tokens, &limits.budget) {
                    BudgetVerdict::Exceeded(reason) => {
                        stopped_by_budget = Some(reason);
                        cap_hit = true;
                    }
                    BudgetVerdict::Warn(reason) => notice = Some(reason),
                    BudgetVerdict::Ok => {}
                }
            }
            if cap_hit {
                iterations += 1;
                if resp.tool_calls.is_empty() && !resp.content.is_empty() {
                    transcript.push(
                        Message::new(Role::Assistant, resp.content.clone())
                            .with_reasoning(resp.reasoning),
                    );
                    self.persist_session(&transcript);
                    let out = LoopOutcome {
                        final_text: resp.content,
                        iterations,
                        usage_total_tokens: total_tokens,
                        input_tokens: total_input,
                        output_tokens: total_output,
                        cost_usd: Some(cost),
                        context_tokens,
                        context_window: own_window,
                        truncated_by_guardrail: stopped_by_budget.is_none(),
                        stopped_by_budget,
                        notice,
                    };
                    return Ok((out, transcript));
                }
                truncated = true;
                break;
            }
            iterations += 1;

            if resp.tool_calls.is_empty() {
                if !resp.content.trim().is_empty() {
                    transcript.push(
                        Message::new(Role::Assistant, resp.content.clone())
                            .with_reasoning(resp.reasoning),
                    );
                }
                self.persist_session(&transcript);
                let out = LoopOutcome {
                    final_text: resp.content.clone(),
                    iterations,
                    usage_total_tokens: total_tokens,
                    input_tokens: total_input,
                    output_tokens: total_output,
                    cost_usd: Some(cost),
                    context_tokens,
                    context_window: own_window,
                    truncated_by_guardrail: truncated,
                    stopped_by_budget: stopped_by_budget.clone(),
                    notice: notice.clone(),
                };
                return Ok((out, transcript));
            }

            // Publish the remaining budget for any subagents spawned below.
            {
                use harxes_core_domain::domain::value_objects::TokenBudget;
                if let Ok(mut b) = self.sub_shared.remaining_budget.lock() {
                    *b = TokenBudget {
                        max_cost_usd: limits.budget.max_cost_usd.map(|c| (c - cost).max(0.0)),
                        max_tokens: limits
                            .budget
                            .max_tokens
                            .map(|t| t.saturating_sub(total_tokens)),
                    };
                }
            }
            // Feed tool calls + results back into the transcript. Calls that
            // only look run together; one that may change something waits for
            // those before it, so an edit and its test can come in one step.
            use harxes_core_domain::domain::services::tool_protocol::{with_follow_ups, FOLLOW_UP};
            let tool_calls = with_follow_ups(resp.tool_calls);
            let mut step = Message::assistant_with_tools(tool_calls.clone());
            step.content = resp.content.clone();
            step.reasoning = resp.reasoning.clone();
            self.publish(&step);
            transcript.push(step);
            let looks = |call: &ToolCall| {
                use harxes_core_domain::domain::services::tool_protocol::ToolId;
                match ToolId::parse(&call.name) {
                    Some(ToolId::Bash | ToolId::Write | ToolId::Edit) => false,
                    Some(_) => true,
                    // Another program's tool may do anything.
                    None => matches!(call.name.as_str(), "Fetch" | "WebSearch"),
                }
            };
            for calls in tool_calls.chunk_by(|one, next| looks(one) && looks(next)) {
                // A check of a change that was not made would mislead.
                let edited = |message: &Message| message.content.contains(" applied to ");
                if calls[0].id.ends_with(FOLLOW_UP) && !transcript.last().is_some_and(edited) {
                    let text = "not run: the change before it was not made";
                    let message = Message::tool_result(calls[0].id.clone(), text);
                    self.publish(&message);
                    transcript.push(message);
                    continue;
                }
                let outputs = futures_util::future::join_all(calls.iter().map(|call| async move {
                    let output = self.execute_call(provider_id, model, call).await;
                    let text = harxes_core_domain::domain::services::tool_protocol::clip_output(
                        output.text,
                    );
                    let message =
                        Message::tool_result(call.id.clone(), text).with_images(output.images);
                    self.publish(&message);
                    message
                }))
                .await;
                transcript.extend(outputs);
            }
            // Count what subagents spent this round toward our own totals.
            {
                use std::sync::atomic::Ordering;
                let si = self.sub_shared.input_tokens.swap(0, Ordering::Relaxed);
                let so = self.sub_shared.output_tokens.swap(0, Ordering::Relaxed);
                total_input += si;
                total_output += so;
                total_tokens += si + so;
                if let Ok(mut spent) = self.sub_shared.cost_usd.lock() {
                    cost += std::mem::take(&mut *spent);
                }
            }
        }

        self.persist_session(&transcript);
        Ok((
            LoopOutcome {
                final_text: match &stopped_by_budget {
                    Some(reason) => format!("[stopped by budget: {reason}]"),
                    None => "[stopped by guardrail]".to_string(),
                },
                iterations,
                usage_total_tokens: total_tokens,
                input_tokens: total_input,
                output_tokens: total_output,
                cost_usd: Some(cost),
                context_tokens,
                context_window: own_window,
                truncated_by_guardrail: truncated,
                stopped_by_budget,
                notice,
            },
            transcript,
        ))
    }

    /// Run a fresh session from a system + user prompt.
    pub async fn run(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        limits: &LoopLimits,
    ) -> Result<LoopOutcome, LlmError> {
        let transcript = vec![
            Message::new(Role::System, system_prompt.to_string()),
            Message::new(Role::User, user_prompt.to_string()),
        ];
        self.run_loop(provider_id, model_id, transcript, limits, None)
            .await
            .map(|(o, _)| o)
    }

    fn persist_session(&self, transcript: &[Message]) {
        if let Some((store, id)) = &self.session {
            use harxes_core_domain::ports::SessionRecord;
            let rec = SessionRecord {
                id: id.clone(),
                created_at: String::new(),
                transcript: transcript.to_vec(),
                // Keep whatever usage log the CLI has already stored.
                turn_usage: store.load(id).map(|r| r.turn_usage).unwrap_or_default(),
                title: None,
                workspace: None,
            };
            let _ = store.save(&rec);
        }
    }
}

#[async_trait::async_trait]
impl crate::ports::AgentPort for AgentLoop {
    async fn models(&self) -> Result<Vec<(String, String)>, String> {
        self.llm.models().await.map_err(|error| error.to_string())
    }

    async fn run(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        limits: &LoopLimits,
    ) -> Result<LoopOutcome, LlmError> {
        self.run(provider_id, model_id, system_prompt, user_prompt, limits)
            .await
    }

    async fn continue_chat(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
    ) -> Result<crate::ports::ConversationResult, LlmError> {
        let mut transcript = history.to_vec();
        transcript.push(message.clone());
        let (outcome, final_transcript) = self
            .run_loop(provider_id, model_id, transcript, limits, None)
            .await?;
        Ok(crate::ports::ConversationResult {
            outcome,
            transcript: final_transcript,
        })
    }

    async fn continue_chat_stream(
        &self,
        provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
        on_delta: TextDeltaSink,
    ) -> Result<crate::ports::ConversationResult, LlmError> {
        let mut transcript = history.to_vec();
        transcript.push(message.clone());
        let (outcome, final_transcript) = self
            .run_loop(provider_id, model_id, transcript, limits, Some(on_delta))
            .await?;
        Ok(crate::ports::ConversationResult {
            outcome,
            transcript: final_transcript,
        })
    }
}

/// What to tell the model as a run nears its step limit, so it can finish
/// instead of being cut off. Said at two thirds, at 90% and on the last step.
fn steps_left_note(done: usize, max: usize) -> Option<String> {
    let left = max.saturating_sub(done);
    if done == 0 || left == 0 {
        return None;
    }
    let advice = if left == 1 {
        "This is the last step: use no more tools, and reply with what is done and what is left."
    } else if done == max * 9 / 10 {
        "Finish now: make the last edit, check it, and write the summary."
    } else if done == max * 2 / 3 {
        "Stop exploring and move on to finishing the task."
    } else {
        return None;
    };
    Some(format!(
        "[Automatic note, not from the user] Steps left in this run: {left}. {advice}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::domain::value_objects::{ToolCall, ToolSpec};
    use harxes_core_domain::ports::{
        AgentResponse, CommandOutput, FileSystemPort, FsError, ShellError, ShellExitStatus,
    };
    use std::sync::{Arc, Mutex};

    /// Scripted fake LLM: pops from a queue of AgentResponses.
    struct FakeLlmScript(Mutex<Vec<AgentResponse>>);

    #[async_trait::async_trait]
    impl LlmPort for FakeLlmScript {
        async fn generate(
            &self,
            _p: &ProviderId,
            _m: &str,
            messages: &[Message],
            tools: &[ToolSpec],
            _t: Option<f64>,
        ) -> Result<AgentResponse, LlmError> {
            let mut q = self.0.lock().unwrap();
            if q.is_empty() {
                return Ok(AgentResponse::text("done", Default::default()));
            }
            let resp = q.remove(0);
            // capture tool spec count into content? no—return as-is.
            let _ = tools;
            let _ = messages;
            Ok(resp)
        }
    }

    struct FakeShell;
    #[async_trait::async_trait]
    impl harxes_core_domain::ports::ShellPort for FakeShell {
        async fn run_command(&self, _wd: &str, cmd: &str) -> Result<CommandOutput, ShellError> {
            Ok(CommandOutput {
                stdout: format!("out:{cmd}"),
                stderr: String::new(),
                exit_status: ShellExitStatus::Success,
            })
        }
    }

    struct FakeFs;
    #[async_trait::async_trait]
    impl FileSystemPort for FakeFs {
        async fn read(&self, p: &str) -> Result<String, FsError> {
            Ok(format!("read:{p}"))
        }
        async fn write(&self, p: &str, c: &str) -> Result<(), FsError> {
            let _ = (p, c);
            Ok(())
        }
        async fn search_text(
            &self,
            query: &str,
            _path: Option<&str>,
            _max_results: usize,
        ) -> Result<harxes_core_domain::ports::TextSearchResult, FsError> {
            Ok(harxes_core_domain::ports::TextSearchResult {
                matches: vec![harxes_core_domain::ports::TextMatch {
                    path: "src/lib.rs".into(),
                    line_number: 7,
                    line: format!("found {query}"),
                }],
                truncated: false,
            })
        }
    }

    fn agent(script: Vec<AgentResponse>) -> AgentLoop {
        AgentLoop::new(
            Arc::new(FakeLlmScript(Mutex::new(script))),
            Arc::new(FakeShell),
            Arc::new(FakeFs),
        )
    }

    #[tokio::test]
    async fn loop_stops_on_text_only_first_turn() {
        let a = agent(vec![]);
        let pid = ProviderId::new("x").unwrap();
        let out = a
            .run(&pid, "m", "sys", "hi", &LoopLimits::default())
            .await
            .unwrap();
        assert_eq!(out.iterations, 1);
        assert!(!out.truncated_by_guardrail);
    }

    #[tokio::test]
    async fn loop_executes_tool_then_text() {
        // turn 1: request a Bash call; turn 2: plain text
        let bash = ToolCall {
            id: "c1".into(),
            name: "Bash".into(),
            arguments: "echo hi".into(),
        };
        let script = vec![
            AgentResponse {
                content: String::new(),
                usage: Default::default(),
                reasoning: None,
                tool_calls: vec![bash],
            },
            AgentResponse::text("all done", Default::default()),
        ];
        let a = agent(script);
        let pid = ProviderId::new("x").unwrap();
        let out = a
            .run(
                &pid,
                "m",
                "sys",
                "do it",
                &LoopLimits {
                    max_iterations: 25,
                    max_total_tokens: 9999,
                    context_window_tokens: 5000,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.iterations, 2);
        assert_eq!(out.final_text, "all done");
    }

    #[tokio::test]
    async fn transient_errors_are_retried_then_succeed() {
        struct FlakyLlm(Mutex<u32>);
        #[async_trait::async_trait]
        impl LlmPort for FlakyLlm {
            async fn generate(
                &self,
                _p: &ProviderId,
                _m: &str,
                _messages: &[Message],
                _tools: &[ToolSpec],
                _t: Option<f64>,
            ) -> Result<AgentResponse, LlmError> {
                let mut n = self.0.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    return Err(LlmError::RateLimited {
                        retry_after: Some(0),
                    });
                }
                Ok(AgentResponse::text("recovered", Default::default()))
            }
        }
        let a = AgentLoop::new(
            Arc::new(FlakyLlm(Mutex::new(0))),
            Arc::new(FakeShell),
            Arc::new(FakeFs),
        );
        let pid = ProviderId::new("x").unwrap();
        use crate::ports::AgentPort;
        let res = AgentPort::continue_chat(
            &a,
            &pid,
            "m",
            &[],
            &Message::new(Role::User, "go"),
            &LoopLimits::default(),
        )
        .await
        .unwrap();
        assert_eq!(res.outcome.final_text, "recovered");
    }

    #[tokio::test]
    async fn a_failing_model_is_replaced_by_a_fallback() {
        struct Picky(Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl LlmPort for Picky {
            async fn generate(
                &self,
                provider: &ProviderId,
                model: &str,
                _: &[Message],
                _: &[ToolSpec],
                _: Option<f64>,
            ) -> Result<AgentResponse, LlmError> {
                self.0.lock().unwrap().push(model.into());
                match model {
                    "good" => Ok(AgentResponse::text("rescued", Default::default())),
                    "locked" => Err(LlmError::Auth {
                        provider: provider.clone(),
                    }),
                    _ => Err(LlmError::Http { status: 404 }),
                }
            }
        }
        let run = |first: &'static str, fallbacks: &[&str]| {
            let llm = Arc::new(Picky(Mutex::new(Vec::new())));
            let agent = AgentLoop::new(llm.clone(), Arc::new(FakeShell), Arc::new(FakeFs))
                .with_fallback_models(fallbacks.iter().map(|m| m.to_string()).collect());
            async move {
                let provider = ProviderId::new("x").unwrap();
                let result = agent
                    .run(&provider, first, "sys", "hi", &LoopLimits::default())
                    .await;
                let tried = llm.0.lock().unwrap().join(" ");
                (result, tried)
            }
        };
        let (result, tried) = run("bad", &["bad", "worse", "good"]).await;
        let outcome = result.unwrap();
        assert_eq!(outcome.final_text, "rescued");
        assert_eq!(
            outcome.notice.as_deref(),
            Some("bad kept failing, so good took over.")
        );
        assert_eq!(tried, "bad worse good");
        // With nothing left, the chosen model's own error is reported.
        let (result, _) = run("bad", &["locked"]).await;
        assert!(matches!(result, Err(LlmError::Http { status: 404 })));
        let (result, tried) = run("locked", &["good"]).await;
        assert!(matches!(result, Err(LlmError::Auth { .. })));
        assert_eq!(tried, "locked");
    }

    #[test]
    fn a_wait_leaves_the_thread_free() {
        let started = std::time::Instant::now();
        let (stopped, stop) = futures_util::future::abortable(pause(30));
        std::thread::spawn(move || stop.abort());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(runtime.block_on(stopped).is_err());
        assert!(started.elapsed().as_secs() < 10);
    }

    #[test]
    fn waits_follow_the_provider_and_have_an_end() {
        let limited = |retry_after| LlmError::RateLimited { retry_after };
        assert_eq!(retry_delay_secs(&limited(Some(45)), 1), Some(45));
        assert_eq!(retry_delay_secs(&limited(Some(3_600)), 1), None);
        assert_eq!(retry_delay_secs(&limited(None), 5), Some(32));
        assert_eq!(retry_delay_secs(&limited(None), 6), None);
        let down = LlmError::Http { status: 503 };
        assert_eq!(retry_delay_secs(&down, 2), Some(4));
        assert_eq!(retry_delay_secs(&down, 3), None);
        assert_eq!(retry_delay_secs(&LlmError::Http { status: 400 }, 1), None);
    }

    #[test]
    fn transient_classification() {
        assert!(is_transient(&LlmError::Timeout));
        assert!(is_transient(&LlmError::RateLimited { retry_after: None }));
        assert!(is_transient(&LlmError::Http { status: 503 }));
        assert!(is_transient(&LlmError::Http { status: 429 }));
        assert!(!is_transient(&LlmError::Http { status: 400 }));
        assert!(is_transient(&LlmError::Request("connection reset".into())));
        assert!(!is_transient(&LlmError::Request("bad request".into())));
        assert!(!is_transient(&LlmError::Auth {
            provider: ProviderId::new("x").unwrap()
        }));
    }

    #[tokio::test]
    async fn agent_tool_runs_a_subagent_and_returns_its_report() {
        let spawn = ToolCall {
            id: "c1".into(),
            name: "Agent".into(),
            arguments: r#"{"description":"count files","prompt":"count the files"}"#.into(),
        };
        let script = vec![
            // parent turn 1: spawn a subagent
            AgentResponse {
                content: String::new(),
                usage: Default::default(),
                reasoning: None,
                tool_calls: vec![spawn],
            },
            // subagent turn: final report (no tools)
            AgentResponse::text("sub report: 3 files", Default::default()),
            // parent turn 2: uses the report
            AgentResponse::text("parent done", Default::default()),
        ];
        let a = agent(script);
        let pid = ProviderId::new("x").unwrap();
        use crate::ports::AgentPort;
        let res = AgentPort::continue_chat(
            &a,
            &pid,
            "m",
            &[],
            &Message::new(Role::User, "go"),
            &LoopLimits::default(),
        )
        .await
        .unwrap();
        assert_eq!(res.outcome.final_text, "parent done");
        let tool_msg = res
            .transcript
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("subagent result fed back");
        assert_eq!(tool_msg.content, "sub report: 3 files");
    }

    #[tokio::test]
    async fn a_chosen_agent_has_only_its_tools() {
        let call = |name: &str, arguments: &str| AgentResponse {
            content: String::new(),
            usage: Default::default(),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: "c".into(),
                name: name.into(),
                arguments: arguments.into(),
            }],
        };
        let kind = AgentKind {
            name: "reader".into(),
            tools: Some(vec!["Read".into()]),
            ..Default::default()
        };
        let run = |responses: Vec<AgentResponse>| {
            let kind = kind.clone();
            async move {
                let a = AgentLoop::new(
                    Arc::new(FakeLlmScript(Mutex::new(responses))),
                    Arc::new(FakeShell),
                    Arc::new(FakeFs),
                )
                .with_agent_kinds(vec![kind]);
                use crate::ports::AgentPort;
                let pid = ProviderId::new("x").unwrap();
                let go = Message::new(Role::User, "go");
                let limits = LoopLimits::default();
                let done = AgentPort::continue_chat(&a, &pid, "m", &[], &go, &limits).await;
                let transcript = done.unwrap().transcript;
                let told = transcript.iter().find(|m| m.role == Role::Tool);
                told.unwrap().content.clone()
            }
        };
        let done = || AgentResponse::text("done", Default::default());
        let wrong = r#"{"description":"d","prompt":"p","agent":"other"}"#;
        let told = run(vec![call("Agent", wrong), done()]).await;
        assert_eq!(told, "there is no agent called other");

        let sub = AgentLoop {
            only: kind.tools.clone(),
            ..AgentLoop::new(
                Arc::new(FakeLlmScript(Mutex::new(vec![]))),
                Arc::new(FakeShell),
                Arc::new(FakeFs),
            )
        };
        let names: Vec<String> = sub.tool_specs().into_iter().map(|spec| spec.id).collect();
        assert_eq!(names, ["Read"]);
        let bash = call("Bash", "ls").tool_calls.remove(0);
        let pid = ProviderId::new("x").unwrap();
        let refused = sub.execute_call(&pid, "m", &bash).await.text;
        assert_eq!(refused, "this agent does not have the tool Bash");
    }

    #[tokio::test]
    async fn commands_in_one_step_run_in_order() {
        #[derive(Default)]
        struct SlowFirst(Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl harxes_core_domain::ports::ShellPort for SlowFirst {
            async fn run_command(
                &self,
                _wd: &str,
                cmd: &str,
            ) -> Result<CommandOutput, harxes_core_domain::ports::ShellError> {
                self.0.lock().unwrap().push(format!("start {cmd}"));
                if cmd == "one" {
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                }
                self.0.lock().unwrap().push(format!("end {cmd}"));
                Ok(CommandOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_status: ShellExitStatus::Success,
                })
            }
        }
        let call = |command: &str| ToolCall {
            id: command.into(),
            name: "Bash".into(),
            arguments: command.into(),
        };
        let script = vec![
            AgentResponse {
                content: String::new(),
                usage: Default::default(),
                reasoning: None,
                tool_calls: vec![call("one"), call("two")],
            },
            AgentResponse::text("done", Default::default()),
        ];
        let shell = Arc::new(SlowFirst::default());
        let a = AgentLoop::new(
            Arc::new(FakeLlmScript(Mutex::new(script))),
            shell.clone(),
            Arc::new(FakeFs),
        );
        use crate::ports::AgentPort;
        let pid = ProviderId::new("x").unwrap();
        let go = Message::new(Role::User, "go");
        AgentPort::continue_chat(&a, &pid, "m", &[], &go, &LoopLimits::default())
            .await
            .unwrap();
        let log = shell.0.lock().unwrap().clone();
        assert_eq!(log, ["start one", "end one", "start two", "end two"]);
    }

    #[tokio::test]
    async fn an_edit_runs_its_check_only_when_it_was_made() {
        let edit = |id: &str, old: &str| ToolCall {
            id: id.into(),
            name: "Edit".into(),
            arguments: serde_json::json!({
                "path": "a.txt", "old_string": old, "new_string": "x", "then": "make test"
            })
            .to_string(),
        };
        let script = vec![
            AgentResponse {
                content: String::new(),
                usage: Default::default(),
                reasoning: None,
                tool_calls: vec![edit("good", "read"), edit("bad", "missing")],
            },
            AgentResponse::text("done", Default::default()),
        ];
        let mut a = agent(script);
        a.require_write_approval = false;
        a.require_bash_approval = false;
        use crate::ports::AgentPort;
        let pid = ProviderId::new("x").unwrap();
        let go = Message::new(Role::User, "go");
        let done = AgentPort::continue_chat(&a, &pid, "m", &[], &go, &LoopLimits::default())
            .await
            .unwrap();
        let calls = &done.transcript[1].tool_calls;
        let names: Vec<_> = calls.iter().map(|call| call.name.as_str()).collect();
        assert_eq!(names, ["Edit", "Bash", "Edit", "Bash"]);
        assert!(!calls[0].arguments.contains("then"));
        assert!(calls[1].arguments.contains("make test"));
        let said: Vec<_> = done.transcript[2..6].iter().map(|m| &m.content).collect();
        assert!(said[0].contains("applied"), "{said:?}");
        assert!(!said[1].contains("not run"), "{said:?}");
        assert!(said[2].contains("edit error"), "{said:?}");
        assert!(said[3].contains("not run"), "{said:?}");
    }

    #[tokio::test]
    async fn pre_tool_hook_blocks_the_tool() {
        struct HookShell;
        #[async_trait::async_trait]
        impl harxes_core_domain::ports::ShellPort for HookShell {
            async fn run_command(
                &self,
                _wd: &str,
                cmd: &str,
            ) -> Result<CommandOutput, harxes_core_domain::ports::ShellError> {
                if cmd.contains("block-tools") {
                    return Ok(CommandOutput {
                        stdout: String::new(),
                        stderr: "nope".into(),
                        exit_status: ShellExitStatus::Failure(1),
                    });
                }
                Ok(CommandOutput {
                    stdout: format!("out:{cmd}"),
                    stderr: String::new(),
                    exit_status: ShellExitStatus::Success,
                })
            }
        }
        let bash = ToolCall {
            id: "c1".into(),
            name: "Bash".into(),
            arguments: "echo hi".into(),
        };
        let script = vec![
            AgentResponse {
                content: String::new(),
                usage: Default::default(),
                reasoning: None,
                tool_calls: vec![bash],
            },
            AgentResponse::text("done", Default::default()),
        ];
        let a = AgentLoop::new(
            Arc::new(FakeLlmScript(Mutex::new(script))),
            Arc::new(HookShell),
            Arc::new(FakeFs),
        )
        .with_tool_hooks(harxes_core_domain::ports::HooksConfig {
            pre_tool: vec![harxes_core_domain::ports::HookRule {
                matcher: "Bash|Read|Write|Edit".into(),
                command: "block-tools".into(),
                plugin: None,
            }],
            ..Default::default()
        });
        let pid = ProviderId::new("x").unwrap();
        use crate::ports::AgentPort;
        let res = AgentPort::continue_chat(
            &a,
            &pid,
            "m",
            &[],
            &Message::new(Role::User, "go"),
            &LoopLimits::default(),
        )
        .await
        .unwrap();
        let tool_msg = res
            .transcript
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("tool result present");
        assert!(tool_msg.content.contains("blocked by pre-tool hook"));
        assert!(tool_msg.content.contains("nope"));
    }

    #[tokio::test]
    async fn budget_cap_stops_the_loop_mid_run() {
        use harxes_core_domain::domain::value_objects::{TokenBudget, TokenUsage};
        // turn 1 wants a tool and costs tokens; the budget dies before turn 2.
        let bash = ToolCall {
            id: "c1".into(),
            name: "Bash".into(),
            arguments: "echo hi".into(),
        };
        let script = vec![
            AgentResponse {
                content: String::new(),
                usage: TokenUsage::new(1_000, 1_000),
                reasoning: None,
                tool_calls: vec![bash],
            },
            AgentResponse::text("should never be reached", Default::default()),
        ];
        let a = agent(script);
        let pid = ProviderId::new("x").unwrap();
        let out = a
            .run(
                &pid,
                "claude-sonnet-4-5",
                "sys",
                "do it",
                &LoopLimits {
                    budget: TokenBudget {
                        // 1k in + 1k out on sonnet ≈ $0.018 — past this cap.
                        max_cost_usd: Some(0.001),
                        max_tokens: None,
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(out.stopped_by_budget.is_some());
        assert!(out.final_text.contains("stopped by budget"));
        // Exactly one paid LLM call ran; its pending tool work was dropped.
        assert_eq!(out.iterations, 1);
    }

    #[tokio::test]
    async fn disabled_tools_reject_model_tool_calls() {
        let response = AgentResponse {
            content: String::new(),
            usage: Default::default(),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "Read".into(),
                arguments: "secret.txt".into(),
            }],
        };
        let a = agent(vec![response]).with_tools_enabled(false);
        let pid = ProviderId::new("x").unwrap();

        let result = a
            .run(&pid, "m", "sys", "read a file", &LoopLimits::default())
            .await;

        assert!(matches!(result, Err(LlmError::Request(_))));
    }

    #[tokio::test]
    async fn loop_truncates_on_iteration_limit() {
        // always returns a tool call -> never stops by itself
        let tc = || ToolCall {
            id: "c1".into(),
            name: "Read".into(),
            arguments: "a.txt".into(),
        };
        let resp = AgentResponse {
            content: String::new(),
            usage: Default::default(),
            reasoning: None,
            tool_calls: vec![tc()],
        };
        // script returns the same response regardless by being long; instead use empty queue => but empty returns text.
        // Force iteration limit by giving many copies then rely on limit.
        let mut script = Vec::new();
        for _ in 0..30 {
            script.push(resp.clone());
        }
        let a = agent(script);
        let pid = ProviderId::new("x").unwrap();
        let out = a
            .run(
                &pid,
                "m",
                "sys",
                "loop forever",
                &LoopLimits {
                    max_iterations: 5,
                    max_total_tokens: 9999,
                    context_window_tokens: 5000,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(out.truncated_by_guardrail);
        assert_eq!(out.iterations, 5);
    }

    #[tokio::test]
    async fn search_tool_returns_workspace_matches() {
        let a = agent(vec![]);
        let pid = ProviderId::new("x").unwrap();
        let output = a
            .execute_call(
                &pid,
                "m",
                &ToolCall {
                    id: "search-1".into(),
                    name: "Search".into(),
                    arguments: r#"{"query":"needle","path":"src"}"#.into(),
                },
            )
            .await
            .text;

        assert_eq!(output, "src/lib.rs:7: found needle");
    }

    struct MemoryFileSystem(Mutex<String>);

    #[async_trait::async_trait]
    impl FileSystemPort for MemoryFileSystem {
        async fn read(&self, path: &str) -> Result<String, FsError> {
            if path != "src/lib.rs" {
                return Err(FsError::NotFound(path.into()));
            }
            Ok(self.0.lock().unwrap().clone())
        }

        async fn write(&self, path: &str, content: &str) -> Result<(), FsError> {
            if path != "src/lib.rs" {
                return Err(FsError::NotFound(path.into()));
            }
            *self.0.lock().unwrap() = content.into();
            Ok(())
        }
    }

    struct PreviewDecider {
        allow: bool,
        previews: Mutex<Vec<String>>,
    }

    impl harxes_core_domain::ports::PermissionDecider for PreviewDecider {
        fn decide_write(&self, _path: &str) -> bool {
            self.allow
        }

        fn decide_write_with_preview(&self, _path: &str, preview: &str) -> bool {
            self.previews.lock().unwrap().push(preview.into());
            self.allow
        }

        fn decide_bash(&self, _command: &str) -> bool {
            false
        }
    }

    fn memory_agent(
        fs: Arc<MemoryFileSystem>,
        decider: Arc<dyn harxes_core_domain::ports::PermissionDecider>,
    ) -> AgentLoop {
        AgentLoop::new(
            Arc::new(FakeLlmScript(Mutex::new(vec![]))),
            Arc::new(FakeShell),
            fs,
        )
        .with_write_approval(true)
        .with_decider(decider)
    }

    #[tokio::test]
    async fn edit_requires_approval_and_shows_diff() {
        let fs = Arc::new(MemoryFileSystem(Mutex::new(
            "fn main() { old(); }\n".into(),
        )));
        let denied = Arc::new(PreviewDecider {
            allow: false,
            previews: Mutex::new(Vec::new()),
        });
        let denied_agent = memory_agent(fs.clone(), denied.clone());

        let denied_result = denied_agent.edit_file("src/lib.rs", "old()", "new()").await;

        assert!(denied_result.contains("was not approved"));
        assert_eq!(*fs.0.lock().unwrap(), "fn main() { old(); }\n");
        {
            let preview = denied.previews.lock().unwrap();
            assert!(preview[0].contains("-fn main() { old(); }"));
            assert!(preview[0].contains("+fn main() { new(); }"));
        }

        let approved = Arc::new(PreviewDecider {
            allow: true,
            previews: Mutex::new(Vec::new()),
        });
        let approved_agent = memory_agent(fs.clone(), approved);
        let approved_result = approved_agent
            .edit_file("src/lib.rs", "old()", "new()")
            .await;

        assert!(approved_result.starts_with("edit applied"));
        assert_eq!(*fs.0.lock().unwrap(), "fn main() { new(); }\n");
    }

    #[tokio::test]
    async fn edit_does_not_overwrite_changes_made_during_review() {
        struct MutatingDecider(Arc<MemoryFileSystem>);
        impl harxes_core_domain::ports::PermissionDecider for MutatingDecider {
            fn decide_write(&self, _path: &str) -> bool {
                true
            }

            fn decide_write_with_preview(&self, _path: &str, _preview: &str) -> bool {
                *self.0 .0.lock().unwrap() = "external change\n".into();
                true
            }

            fn decide_bash(&self, _command: &str) -> bool {
                false
            }
        }

        let fs = Arc::new(MemoryFileSystem(Mutex::new("old\n".into())));
        let agent = memory_agent(fs.clone(), Arc::new(MutatingDecider(fs.clone())));

        let result = agent.edit_file("src/lib.rs", "old", "new").await;

        assert!(result.contains("changed after the preview"));
        assert_eq!(*fs.0.lock().unwrap(), "external change\n");
    }

    #[tokio::test]
    async fn write_blocked_by_policy() {
        use harxes_core_domain::domain::value_objects::PermissionPolicy;
        let shell = Arc::new(FakeShell);
        let fsys = Arc::new(FakeFs);
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![])));
        let a = AgentLoop::new(llm, shell, fsys).with_policy(PermissionPolicy {
            allow_globs: vec!["/ok/**".to_string()],
            deny_globs: vec![],
        });

        let out = a.write_file_parts("bad.txt", "secret").await;
        assert!(out.contains("permission required"));

        let ok = a.write_file_parts("/ok/a.txt", "hi").await;
        assert!(ok.starts_with("write applied"));
    }

    #[tokio::test]
    async fn long_files_are_read_in_parts() {
        let lines: Vec<String> = (1..=5).map(|n| format!("line {n}")).collect();
        let fsys = Arc::new(MemoryFileSystem(Mutex::new(lines.join("\n"))));
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![])));
        let agent = AgentLoop::new(llm, Arc::new(FakeShell), fsys);
        let read = |offset, limit| agent.read_file("src/lib.rs", offset, limit);
        assert_eq!(read(1, 9).await, lines.join("\n"));
        assert_eq!(
            read(2, 2).await,
            "[lines 2-3 of 5; continue with offset 4]\nline 2\nline 3"
        );
        assert_eq!(read(5, 9).await, "[lines 5-5 of 5]\nline 5");
        assert!(read(6, 1).await.starts_with("read error"));
    }

    #[tokio::test]
    async fn an_image_read_by_the_agent_reaches_the_model() {
        use harxes_core_domain::domain::value_objects::ImageRef;

        struct Pictures;
        #[async_trait::async_trait]
        impl FileSystemPort for Pictures {
            async fn read(&self, _: &str) -> Result<String, FsError> {
                Err(FsError::Io("not text".into()))
            }
            async fn read_bytes(&self, path: &str) -> Result<Vec<u8>, FsError> {
                Ok(path.as_bytes().to_vec())
            }
            async fn write(&self, _: &str, _: &str) -> Result<(), FsError> {
                Ok(())
            }
        }
        struct Store;
        impl harxes_core_domain::ports::ImageStorePort for Store {
            fn store(&self, bytes: &[u8]) -> Result<ImageRef, String> {
                if bytes == b"bad.png" {
                    return Err("damaged".into());
                }
                Ok(ImageRef {
                    path: String::from_utf8_lossy(bytes).into(),
                    media_type: "image/png".into(),
                })
            }
        }
        let read = |id: &str, path: &str| ToolCall {
            id: id.into(),
            name: "Read".into(),
            arguments: format!(r#"{{"path":"{path}"}}"#),
        };
        let step = AgentResponse {
            content: String::new(),
            usage: Default::default(),
            reasoning: None,
            tool_calls: vec![read("1", "ok.PNG"), read("2", "bad.png")],
        };
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![step])));
        let agent = AgentLoop::new(llm, Arc::new(FakeShell), Arc::new(Pictures))
            .with_image_store(Arc::new(Store));
        let start = vec![Message::new(Role::User, "look")];
        let provider = ProviderId::new("p").unwrap();
        let (_, transcript) = agent
            .run_loop(&provider, "m", start, &LoopLimits::default(), None)
            .await
            .unwrap();
        let results: Vec<&Message> = transcript.iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(results[0].images[0].path, "ok.PNG");
        assert_eq!(results[0].content, "[image attached]");
        assert!(results[1].images.is_empty());
        assert_eq!(results[1].content, "read error: damaged");
    }

    #[tokio::test]
    async fn external_tools_run_only_when_allowed() {
        use harxes_core_domain::ports::{PermissionDecider, ToolApproval, ToolBackendPort};

        struct Echo;
        #[async_trait::async_trait]
        impl ToolBackendPort for Echo {
            fn tool_specs(&self) -> Vec<harxes_core_domain::domain::value_objects::ToolSpec> {
                Vec::new()
            }
            fn owns(&self, name: &str) -> bool {
                name == "mcp__x__echo"
            }
            async fn call_tool(
                &self,
                _: &str,
                arguments: &str,
            ) -> harxes_core_domain::ports::ToolReply {
                arguments.into()
            }
        }
        struct Only(&'static str);
        impl PermissionDecider for Only {
            fn decide_write(&self, _: &str) -> bool {
                false
            }
            fn decide_bash(&self, _: &str) -> bool {
                false
            }
            fn decide_tool(&self, approval: &ToolApproval) -> bool {
                assert!(approval.description.contains("payload"));
                approval.allow_key == self.0
            }
        }
        let agent = || {
            let llm = Arc::new(FakeLlmScript(Mutex::new(vec![])));
            AgentLoop::new(llm, Arc::new(FakeShell), Arc::new(FakeFs))
                .with_tool_backend(Arc::new(Echo))
        };
        let call = ToolCall {
            id: "1".into(),
            name: "mcp__x__echo".into(),
            arguments: "payload".into(),
        };
        let provider = ProviderId::new("p").unwrap();
        let denied = agent().with_decider(Arc::new(Only("other")));
        let output = denied.execute_call(&provider, "m", &call).await.text;
        assert!(output.starts_with("permission denied"), "{output}");
        let output = agent().execute_call(&provider, "m", &call).await.text;
        assert!(output.starts_with("permission required"), "{output}");
        let allowed = agent().with_decider(Arc::new(Only("mcp__x__echo")));
        assert_eq!(
            allowed.execute_call(&provider, "m", &call).await.text,
            "payload"
        );
    }

    #[test]
    fn the_model_hears_about_the_step_limit_in_time() {
        let told: Vec<usize> = (0..200)
            .filter(|step| steps_left_note(*step, 200).is_some())
            .collect();
        assert_eq!(told, [133, 180, 199]);
        assert!(steps_left_note(199, 200).unwrap().contains("last step"));
        // A one-step run is not told on its first step.
        assert_eq!(steps_left_note(0, 1), None);
    }

    #[tokio::test]
    async fn the_step_limit_note_stays_out_of_the_chat() {
        let step = |id: &str| AgentResponse {
            content: String::new(),
            usage: Default::default(),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: "Read".into(),
                arguments: r#"{"path":"a"}"#.into(),
            }],
        };
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![step("1"), step("2")])));
        let agent = AgentLoop::new(llm, Arc::new(FakeShell), Arc::new(FakeFs));
        let limits = LoopLimits {
            max_iterations: 3,
            ..Default::default()
        };
        let start = vec![Message::new(Role::User, "go")];
        let provider = ProviderId::new("p").unwrap();
        let (outcome, transcript) = agent
            .run_loop(&provider, "m", start, &limits, None)
            .await
            .unwrap();
        assert_eq!(outcome.final_text, "done");
        let users = transcript.iter().filter(|m| m.role == Role::User).count();
        assert_eq!(users, 1);
    }

    // E2E: a dangerous bash command is gated by the decider (returns denied).
    #[tokio::test]
    async fn dangerous_bash_is_gated_by_decider() {
        use harxes_core_domain::ports::PermissionDecider;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DenyAll(AtomicBool);
        impl PermissionDecider for DenyAll {
            fn decide_write(&self, _: &str) -> bool {
                true
            }
            fn decide_bash(&self, _: &str) -> bool {
                !self.0.load(Ordering::SeqCst)
            }
        }

        let shell = Arc::new(FakeShell);
        let fsys = Arc::new(FakeFs);
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![])));
        let gate = Arc::new(DenyAll(AtomicBool::new(true))); // deny first
        let a = AgentLoop::new(llm, shell, fsys).with_decider(gate);

        // Dangerous prefix -> decider consulted and denies.
        let denied = a.run_bash("rm -rf /", false).await;
        assert!(denied.contains("permission denied"), "got: {denied}");

        // Safe command runs without consulting the decider.
        let ran = a.run_bash("echo hi", false).await;
        assert!(ran.contains("exit=0"));

        let gate = Arc::new(DenyAll(AtomicBool::new(true)));
        let requires_approval = AgentLoop::new(
            Arc::new(FakeLlmScript(Mutex::new(vec![]))),
            Arc::new(FakeShell),
            Arc::new(FakeFs),
        )
        .with_decider(gate)
        .with_bash_approval(true);
        let denied = requires_approval.run_bash("echo hi", false).await;
        assert!(denied.contains("permission denied"));
    }

    #[tokio::test]
    async fn persists_session_on_completion() {
        use harxes_core_domain::ports::{SessionRecord, SessionStorePort};
        use std::sync::{Arc, Mutex};

        struct MemStore(Mutex<Vec<SessionRecord>>);
        impl SessionStorePort for MemStore {
            fn save(
                &self,
                s: &SessionRecord,
            ) -> Result<(), harxes_core_domain::ports::SessionStoreError> {
                self.0.lock().unwrap().push(s.clone());
                Ok(())
            }
            fn load(&self, _id: &str) -> Option<SessionRecord> {
                None
            }
        }

        let store = Arc::new(MemStore(Mutex::new(vec![])));
        let llm = Arc::new(FakeLlmScript(Mutex::new(vec![])));
        let a = AgentLoop::new(llm, Arc::new(FakeShell), Arc::new(FakeFs))
            .with_session(store.clone(), "sess-1");

        let pid = ProviderId::new("x").unwrap();
        a.run(&pid, "m", "sys", "hello", &LoopLimits::default())
            .await
            .unwrap();
        assert_eq!(store.0.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn continue_chat_appends_user_turn() {
        use crate::ports::AgentPort;
        let a = agent(vec![]);
        let pid = ProviderId::new("x").unwrap();
        let history = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, "first"),
        ];
        let res = a
            .continue_chat(
                &pid,
                "m",
                &history,
                &Message::new(Role::User, "second"),
                &LoopLimits::default(),
            )
            .await
            .unwrap();
        assert_eq!(res.outcome.iterations, 1);
        // transcript should include system + first user + second user + assistant reply
        assert!(res.transcript.iter().any(|m| m.content == "second"));
    }

    #[tokio::test]
    async fn continue_chat_stream_forwards_text_deltas() {
        use crate::ports::AgentPort;
        let a = agent(vec![]);
        let pid = ProviderId::new("x").unwrap();
        let deltas = Arc::new(Mutex::new(Vec::new()));
        let captured = deltas.clone();
        let on_delta: TextDeltaSink = Arc::new(move |text| captured.lock().unwrap().push(text));

        let result = a
            .continue_chat_stream(
                &pid,
                "m",
                &[],
                &Message::new(Role::User, "hello"),
                &LoopLimits::default(),
                on_delta,
            )
            .await
            .unwrap();

        assert_eq!(result.outcome.final_text, "done");
        assert_eq!(*deltas.lock().unwrap(), ["done"]);
    }
}
