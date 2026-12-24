use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use copilot_sdk::tool::ToolHandler;
use copilot_sdk::types::{
    CreateSessionOptions, MessageOptions, SystemMessageConfig, Tool, ToolInvocation, ToolResult,
};
use copilot_sdk::{Client, ClientMode, ClientOptions, OwnedRuntimeOptions, RuntimeConnection};
use harxes_app::ports::{AgentPort, ConversationResult};
use harxes_app::usecases::agent_loop::{LoopLimits, LoopOutcome};
use harxes_core_domain::domain::value_objects::{Message, ProviderId, Role};
use harxes_core_domain::ports::{
    CommandOutput, FileSystemPort, ShellExitStatus, ShellPort, TextDeltaSink,
};
use harxes_infra_fs::WorkspaceFileSystem;
use harxes_infra_shell::TokioCommandShell;
use serde_json::{json, Value};
use tokio::process::Command as TokioCommand;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::mpsc,
};

pub const TOKEN_KEY: &str = "HARXES_GITHUB_COPILOT_TOKEN";

#[derive(Debug)]
pub enum LoginUpdate {
    DeviceCode { code: String, login_url: String },
    Complete,
    Failed(String),
}

const GH_LOGIN_ARGS: [&str; 9] = [
    "auth",
    "login",
    "--hostname",
    "github.com",
    "--web",
    "--git-protocol",
    "https",
    "--skip-ssh-key",
    "--clipboard",
];

pub fn github_auth_available() -> bool {
    if ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return true;
    }

    Command::new("gh")
        .args(["auth", "status", "--hostname", "github.com"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub async fn github_cli_login(updates: std::sync::mpsc::Sender<LoginUpdate>) -> Result<(), String> {
    if github_auth_available() {
        return Ok(());
    }

    let mut child = TokioCommand::new("gh")
        .args(GH_LOGIN_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "GitHub CLI (`gh`) is required. Install it, then sign in from Harxes.".to_string()
            } else {
                format!("Could not start GitHub CLI login: {error}")
            }
        })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not capture GitHub CLI login output.".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Could not capture GitHub CLI login errors.".to_string())?;
    let (output_tx, mut output_rx) = mpsc::unbounded_channel();
    let stdout_task = tokio::spawn(forward_login_output(stdout, false, output_tx.clone()));
    let stderr_task = tokio::spawn(forward_login_output(stderr, true, output_tx.clone()));
    drop(output_tx);

    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut device_code_sent = false;
    let mut output_open = true;
    let mut wait = Box::pin(child.wait());
    let status = loop {
        tokio::select! {
            status = &mut wait => {
                break status.map_err(|error| format!("Could not wait for GitHub CLI login: {error}"))?;
            }
            output = output_rx.recv(), if output_open => {
                match output {
                    Some((is_stderr, bytes)) => {
                        process_login_output(
                            is_stderr,
                            bytes,
                            &mut stdout_bytes,
                            &mut stderr_bytes,
                            &mut device_code_sent,
                            &updates,
                        )?;
                    }
                    None => output_open = false,
                }
            }
        }
    };

    stdout_task
        .await
        .map_err(|error| format!("GitHub CLI output task failed: {error}"))?
        .map_err(|error| format!("Could not read GitHub CLI output: {error}"))?;
    stderr_task
        .await
        .map_err(|error| format!("GitHub CLI error-output task failed: {error}"))?
        .map_err(|error| format!("Could not read GitHub CLI errors: {error}"))?;

    while let Ok((is_stderr, bytes)) = output_rx.try_recv() {
        process_login_output(
            is_stderr,
            bytes,
            &mut stdout_bytes,
            &mut stderr_bytes,
            &mut device_code_sent,
            &updates,
        )?;
    }

    if !status.success() {
        let detail = if stderr_bytes.is_empty() {
            String::from_utf8_lossy(&stdout_bytes)
        } else {
            String::from_utf8_lossy(&stderr_bytes)
        };
        let detail = detail.trim();
        return Err(if detail.is_empty() {
            format!("GitHub CLI login exited with status {status}.")
        } else {
            format!("GitHub CLI login failed: {detail}")
        });
    }

    if github_auth_available() {
        Ok(())
    } else {
        Err("GitHub CLI finished login but no GitHub credentials were found.".into())
    }
}

async fn forward_login_output<R>(
    mut reader: R,
    is_stderr: bool,
    output: mpsc::UnboundedSender<(bool, Vec<u8>)>,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = [0; 512];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        output
            .send((is_stderr, buffer[..count].to_vec()))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "login UI closed"))?;
    }
}

fn process_login_output(
    is_stderr: bool,
    bytes: Vec<u8>,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
    device_code_sent: &mut bool,
    updates: &std::sync::mpsc::Sender<LoginUpdate>,
) -> Result<(), String> {
    if is_stderr {
        stderr.extend_from_slice(&bytes);
    } else {
        stdout.extend_from_slice(&bytes);
    }
    if !*device_code_sent {
        let mut output = stdout.clone();
        output.extend_from_slice(stderr);
        if let Some(code) = extract_device_code(&String::from_utf8_lossy(&output)) {
            updates
                .send(LoginUpdate::DeviceCode {
                    code,
                    login_url: "https://github.com/login/device".into(),
                })
                .map_err(|_| "The GitHub sign-in window was closed.".to_string())?;
            *device_code_sent = true;
        }
    }
    Ok(())
}

fn extract_device_code(output: &str) -> Option<String> {
    output
        .as_bytes()
        .windows(9)
        .find(|code| {
            code[4] == b'-'
                && code[..4].iter().all(u8::is_ascii_alphanumeric)
                && code[5..].iter().all(u8::is_ascii_alphanumeric)
        })
        .and_then(|code| String::from_utf8(code.to_vec()).ok())
}

struct WorkspaceTools {
    workspace: PathBuf,
    fs: WorkspaceFileSystem,
    shell: TokioCommandShell,
    approval_gate: Arc<crate::compose::ApprovalGate>,
    decider: Arc<crate::compose::GateDecider>,
}

impl WorkspaceTools {
    fn definitions(self: &Arc<Self>) -> Vec<Tool> {
        vec![
            Tool::new("workspace_bash")
                .with_description("Run a shell command in the selected workspace.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Shell command to run." }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }))
                .with_skip_permission(true)
                .with_handler(self.clone()),
            Tool::new("workspace_read")
                .with_description("Read a UTF-8 file inside the selected workspace.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }))
                .with_skip_permission(true)
                .with_handler(self.clone()),
            Tool::new("workspace_search")
                .with_description("Search for literal text in workspace text files. Large or binary files and common generated directories may be skipped.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Literal text to find." },
                        "path": { "type": "string", "description": "Optional workspace-relative file or directory." },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 200 }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }))
                .with_skip_permission(true)
                .with_handler(self.clone()),
            Tool::new("workspace_write")
                .with_description("Replace a UTF-8 file inside the selected workspace after showing a diff for approval.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "content": { "type": "string", "description": "Complete file contents." }
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }))
                .with_skip_permission(true)
                .with_handler(self.clone()),
            Tool::new("workspace_edit")
                .with_description("Apply a unique exact text patch inside the selected workspace; the diff must be approved before writing.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "old_string": { "type": "string", "description": "Exact existing text to replace; must match once." },
                        "new_string": { "type": "string", "description": "Replacement text." }
                    },
                    "required": ["path", "old_string", "new_string"],
                    "additionalProperties": false
                }))
                .with_skip_permission(true)
                .with_handler(self.clone()),
        ]
    }

    async fn call_tool(
        &self,
        invocation: ToolInvocation,
    ) -> Result<ToolResult, copilot_sdk::Error> {
        match invocation.tool_name.as_str() {
            "workspace_bash" => {
                let Some(command) = invocation.arguments.get("command").and_then(Value::as_str)
                else {
                    return Ok(ToolResult::Text(
                        "tool error: command must be a string".into(),
                    ));
                };
                // Respect the user's always-allow list before asking.
                let decider = self.decider.clone();
                let cmd_for_decider = command.to_string();
                let approved = tokio::task::spawn_blocking(move || {
                    use harxes_core_domain::ports::PermissionDecider;
                    decider.decide_bash(&cmd_for_decider)
                })
                .await
                .map_err(|e| format!("could not complete approval: {e}"));
                match approved {
                    Ok(true) => {}
                    Ok(false) => {
                        return Ok(ToolResult::Text(
                            "permission denied: command was not approved".into(),
                        ));
                    }
                    Err(error) => {
                        return Ok(ToolResult::Text(format!("permission error: {error}")));
                    }
                }
                let working_dir = self.workspace.to_string_lossy();
                let result = match self.shell.run_command(&working_dir, command).await {
                    Ok(result) => result,
                    Err(error) => {
                        return Ok(ToolResult::Text(format!("shell error: {error}")));
                    }
                };
                Ok(ToolResult::Text(format_command_output(result)))
            }
            "workspace_read" => {
                let Some(path) = invocation.arguments.get("path").and_then(Value::as_str) else {
                    return Ok(ToolResult::Text("tool error: path must be a string".into()));
                };
                let result = self.fs.read(path).await;
                Ok(ToolResult::Text(match result {
                    Ok(contents) => contents,
                    Err(error) => format!("read error: {error}"),
                }))
            }
            "workspace_search" => {
                let Some(query) = invocation.arguments.get("query").and_then(Value::as_str) else {
                    return Ok(ToolResult::Text(
                        "tool error: query must be a string".into(),
                    ));
                };
                let path = invocation.arguments.get("path").and_then(Value::as_str);
                let max_results = invocation
                    .arguments
                    .get("max_results")
                    .and_then(Value::as_u64)
                    .and_then(|value| usize::try_from(value).ok())
                    .unwrap_or(50);
                let result = self.fs.search_text(query, path, max_results).await;
                Ok(ToolResult::Text(match result {
                    Ok(result) if result.matches.is_empty() && !result.truncated => {
                        "No matches found.".into()
                    }
                    Ok(result) => {
                        let mut output = result
                            .matches
                            .into_iter()
                            .map(|found| {
                                format!("{}:{}: {}", found.path, found.line_number, found.line)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if output.is_empty() {
                            output.push_str("No matches found.");
                        }
                        if result.truncated {
                            output.push_str(
                                "\nSearch was incomplete or reached its result limit; narrow the query or path for more.",
                            );
                        }
                        output
                    }
                    Err(error) => format!("search error: {error}"),
                }))
            }
            "workspace_write" => {
                let Some(path) = invocation.arguments.get("path").and_then(Value::as_str) else {
                    return Ok(ToolResult::Text("tool error: path must be a string".into()));
                };
                let Some(content) = invocation.arguments.get("content").and_then(Value::as_str)
                else {
                    return Ok(ToolResult::Text(
                        "tool error: content must be a string".into(),
                    ));
                };
                let original = match self.read_optional_file(path).await {
                    Ok(original) => original,
                    Err(error) => return Ok(ToolResult::Text(format!("write error: {error}"))),
                };
                let result = self
                    .approve_and_write(path, original, content, "write")
                    .await;
                Ok(ToolResult::Text(result))
            }
            "workspace_edit" => {
                let Some(path) = invocation.arguments.get("path").and_then(Value::as_str) else {
                    return Ok(ToolResult::Text("tool error: path must be a string".into()));
                };
                let Some(old_string) = invocation
                    .arguments
                    .get("old_string")
                    .and_then(Value::as_str)
                else {
                    return Ok(ToolResult::Text(
                        "tool error: old_string must be a string".into(),
                    ));
                };
                let Some(new_string) = invocation
                    .arguments
                    .get("new_string")
                    .and_then(Value::as_str)
                else {
                    return Ok(ToolResult::Text(
                        "tool error: new_string must be a string".into(),
                    ));
                };
                let original = match self.fs.read(path).await {
                    Ok(original) => original,
                    Err(error) => return Ok(ToolResult::Text(format!("edit error: {error}"))),
                };
                let updated = match harxes_app::services::file_edit::apply_exact_patch(
                    &original, old_string, new_string,
                ) {
                    Ok(updated) => updated,
                    Err(error) => return Ok(ToolResult::Text(format!("edit error: {error}"))),
                };
                let result = self
                    .approve_and_write(path, Some(original), &updated, "edit")
                    .await;
                Ok(ToolResult::Text(result))
            }
            _ => Ok(ToolResult::Text(format!(
                "tool error: unknown workspace tool {}",
                invocation.tool_name
            ))),
        }
    }

    async fn read_optional_file(&self, path: &str) -> Result<Option<String>, String> {
        match self.fs.read(path).await {
            Ok(contents) => Ok(Some(contents)),
            Err(harxes_core_domain::ports::FsError::NotFound(_)) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn approve_and_write(
        &self,
        path: &str,
        original: Option<String>,
        updated: &str,
        operation: &str,
    ) -> String {
        if let Err(error) = self.fs.validate_write_path(path).await {
            return format!("{operation} error: {error}");
        }
        if original.as_deref() == Some(updated) {
            return format!("{operation}: no changes for {path}");
        }
        let preview =
            harxes_app::services::file_edit::unified_preview(path, original.as_deref(), updated);
        let description = format!("Review proposed {operation} of {path}:\n{preview}");
        match self.request_approval(description).await {
            Ok(true) => {}
            Ok(false) => {
                return format!("permission denied: {operation} of {path} was not approved")
            }
            Err(error) => return format!("permission error: {error}"),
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
        match self.fs.write(path, updated).await {
            Ok(()) => format!("{operation} applied to {path} ({} bytes)", updated.len()),
            Err(error) => format!("{operation} error: {error}"),
        }
    }

    async fn request_approval(&self, description: String) -> Result<bool, String> {
        let gate = self.approval_gate.clone();
        tokio::task::spawn_blocking(move || gate.request(&description))
            .await
            .map_err(|error| format!("could not complete approval: {error}"))
    }
}

#[async_trait]
impl ToolHandler for WorkspaceTools {
    async fn call(&self, invocation: ToolInvocation) -> Result<ToolResult, copilot_sdk::Error> {
        self.call_tool(invocation).await
    }
}

fn format_command_output(output: CommandOutput) -> String {
    let code = match output.exit_status {
        ShellExitStatus::Success => 0,
        ShellExitStatus::Failure(code) => code,
    };
    format!(
        "exit={code} stdout={} stderr={}",
        output.stdout.trim(),
        output.stderr.trim()
    )
}

pub struct CopilotAgent {
    token: Option<String>,
    workspace: Option<PathBuf>,
    approval_gate: Arc<crate::compose::ApprovalGate>,
    decider: Arc<crate::compose::GateDecider>,
    /// Lazily started Copilot runtime, reused across turns to avoid paying
    /// process startup latency on every message. Reset on error.
    client: tokio::sync::Mutex<Option<Client>>,
}

impl CopilotAgent {
    pub fn new(
        token: Option<String>,
        workspace: Option<PathBuf>,
        approval_gate: Arc<crate::compose::ApprovalGate>,
        decider: Arc<crate::compose::GateDecider>,
    ) -> Self {
        Self {
            token,
            workspace,
            approval_gate,
            decider,
            client: tokio::sync::Mutex::new(None),
        }
    }

    async fn respond(
        &self,
        model_id: &str,
        system_prompt: String,
        prompt: String,
        max_tool_turns: u32,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<String, harxes_core_domain::ports::LlmError> {
        let mut options = ClientOptions::new(ClientMode::Empty).with_github(|github| {
            if let Some(token) = &self.token {
                github
                    .with_token(token.clone())
                    .with_use_logged_in_user(false)
            } else {
                github.with_use_logged_in_user(true)
            }
        });
        let runtime_dir =
            PathBuf::from(crate::compose::default_config_dir()).join("copilot-runtime");
        std::fs::create_dir_all(&runtime_dir).map_err(|error| {
            copilot_request_error(format!("could not prepare Copilot runtime: {error}"))
        })?;
        // bundled-cli feature only: the in-process runtime (SDK default) is not
        // compiled in, so spawn the bundled CLI over stdio.
        let runtime = RuntimeConnection::for_spawned_stdio(copilot_sdk::SpawnedProcessOptions {
            owned: OwnedRuntimeOptions::new().with_base_directory(runtime_dir),
            ..Default::default()
        });
        options = options.with_runtime(runtime);

        let mut guard = self.client.lock().await;
        if guard.is_none() {
            let started = Client::start(options).await.map_err(|error| {
                copilot_request_error(format!("could not start Copilot: {error}"))
            })?;
            *guard = Some(started);
        }
        let client = guard.as_ref().expect("client just ensured");
        let result = self
            .run_session(
                client,
                model_id,
                system_prompt,
                prompt,
                max_tool_turns,
                on_delta,
            )
            .await;
        match result {
            Ok(response) => Ok(response),
            Err(error) => {
                // The runtime may be wedged: stop it (ignore cleanup errors —
                // the turn already failed) and start fresh next turn.
                if let Some(client) = guard.take() {
                    let _ = client.stop().await;
                }
                Err(error)
            }
        }
    }

    async fn run_session(
        &self,
        client: &Client,
        model_id: &str,
        system_prompt: String,
        prompt: String,
        max_tool_turns: u32,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<String, harxes_core_domain::ports::LlmError> {
        let mut config = CreateSessionOptions::default()
            .with_model(if model_id.trim().is_empty() {
                "auto"
            } else {
                model_id
            })
            .with_client_name("Harxes")
            .with_system_message(SystemMessageConfig::new().with_content(system_prompt))
            .with_execution(|execution| execution.with_max_tool_turns(max_tool_turns))
            .with_events(|events| events.with_streaming(on_delta.is_some()));

        // MCP servers from .harxes/mcp.json (project) or ~/.harxes/mcp.json:
        // the Copilot runtime manages them natively.
        {
            if let Some(cfg) = crate::compose::load_mcp_config() {
                if !cfg.servers.is_empty() {
                    let mut servers = copilot_sdk::IndexMap::new();
                    for (name, sc) in cfg.servers {
                        servers.insert(
                            name,
                            copilot_sdk::types::McpServerConfig::Stdio(
                                copilot_sdk::types::McpStdioServerConfig {
                                    command: sc.command,
                                    args: sc.args,
                                    ..Default::default()
                                },
                            ),
                        );
                    }
                    config = config.with_mcp(|mcp| mcp.with_servers(servers));
                }
            }
        }

        if let Some(workspace) = &self.workspace {
            let tools = Arc::new(WorkspaceTools {
                workspace: workspace.clone(),
                fs: WorkspaceFileSystem::new(workspace).map_err(|error| {
                    copilot_request_error(format!("could not open workspace: {error}"))
                })?,
                shell: TokioCommandShell::new(120),
                approval_gate: self.approval_gate.clone(),
                decider: self.decider.clone(),
            });
            let definitions = tools.definitions();
            config = config
                .with_working_directory(workspace)
                .with_tools(|options| {
                    options.with_definitions(definitions).with_available_tools([
                        "custom:workspace_bash",
                        "custom:workspace_read",
                        "custom:workspace_search",
                        "custom:workspace_write",
                        "custom:workspace_edit",
                    ])
                });
        } else {
            config =
                config.with_tools(|options| options.with_available_tools(Vec::<String>::new()));
        }

        let session = client.create_session(config).await.map_err(|error| {
            copilot_request_error(format!("could not create Copilot session: {error}"))
        })?;
        let message = MessageOptions::new(prompt).with_wait_timeout(Duration::from_secs(600));
        let response = if let Some(on_delta) = on_delta {
            let mut events = session.subscribe();
            let response = session.send_and_wait(message);
            tokio::pin!(response);
            let mut events_open = true;
            loop {
                tokio::select! {
                    result = &mut response => {
                        break result.map_err(|error| {
                            copilot_request_error(format!("Copilot request failed: {error}"))
                        })?;
                    }
                    event = events.recv(), if events_open => match event {
                        Ok(event)
                            if event.agent_id.is_none()
                                && event.event_type == "assistant.message_delta" =>
                        {
                            if let Some(text) = event.data.get("deltaContent").and_then(Value::as_str) {
                                on_delta(text.to_string());
                            }
                        }
                        Ok(_) => {}
                        Err(_) => events_open = false,
                    }
                }
            }
        } else {
            session.send_and_wait(message).await.map_err(|error| {
                copilot_request_error(format!("Copilot request failed: {error}"))
            })?
        };
        let content = response
            .and_then(|event| {
                event
                    .data
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|content| !content.trim().is_empty())
            .ok_or_else(|| copilot_request_error("Copilot returned no response text".into()))?;
        session.disconnect().await.map_err(|error| {
            copilot_request_error(format!("could not close Copilot session: {error}"))
        })?;
        Ok(content)
    }
}

#[async_trait]
impl AgentPort for CopilotAgent {
    async fn run(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        limits: &LoopLimits,
    ) -> Result<LoopOutcome, harxes_core_domain::ports::LlmError> {
        let prompt = format!("Current user message:\n{user_prompt}");
        let final_text = self
            .respond(
                model_id,
                system_prompt.to_string(),
                prompt,
                tool_turn_limit(limits),
                None,
            )
            .await?;
        Ok(copilot_outcome(final_text))
    }

    async fn continue_chat(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        user_prompt: &str,
        limits: &LoopLimits,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        let trimmed_history = harxes_core_domain::domain::value_objects::trim_to_budget(
            history.to_vec(),
            limits.context_window_tokens,
        );
        let prompt = format_history(&trimmed_history, user_prompt);
        let system_prompt = trimmed_history
            .iter()
            .find(|message| message.role == Role::System)
            .map(|message| message.content.clone())
            .unwrap_or_else(|| "You are Harxes, a helpful assistant.".into());
        let final_text = self
            .respond(
                model_id,
                system_prompt,
                prompt,
                tool_turn_limit(limits),
                None,
            )
            .await?;
        let outcome = copilot_outcome(final_text.clone());
        let mut transcript = history.to_vec();
        transcript.push(Message::new(Role::User, user_prompt));
        transcript.push(Message::new(Role::Assistant, final_text));
        Ok(ConversationResult {
            outcome,
            transcript,
        })
    }

    async fn continue_chat_stream(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        user_prompt: &str,
        limits: &LoopLimits,
        on_delta: TextDeltaSink,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        let trimmed_history = harxes_core_domain::domain::value_objects::trim_to_budget(
            history.to_vec(),
            limits.context_window_tokens,
        );
        let prompt = format_history(&trimmed_history, user_prompt);
        let system_prompt = trimmed_history
            .iter()
            .find(|message| message.role == Role::System)
            .map(|message| message.content.clone())
            .unwrap_or_else(|| "You are Harxes, a helpful assistant.".into());
        let final_text = self
            .respond(
                model_id,
                system_prompt,
                prompt,
                tool_turn_limit(limits),
                Some(on_delta),
            )
            .await?;
        let outcome = copilot_outcome(final_text.clone());
        let mut transcript = history.to_vec();
        transcript.push(Message::new(Role::User, user_prompt));
        transcript.push(Message::new(Role::Assistant, final_text));
        Ok(ConversationResult {
            outcome,
            transcript,
        })
    }
}

fn tool_turn_limit(limits: &LoopLimits) -> u32 {
    u32::try_from(limits.max_iterations).unwrap_or(u32::MAX)
}

fn format_history(history: &[Message], current_prompt: &str) -> String {
    let mut prompt = String::new();
    for message in history {
        let label = match message.role {
            Role::System => continue,
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => "Previous tool result",
        };
        if !message.content.trim().is_empty() {
            prompt.push_str(label);
            prompt.push_str(":\n");
            prompt.push_str(&message.content);
            prompt.push_str("\n\n");
        }
    }
    prompt.push_str("Current user message:\n");
    prompt.push_str(current_prompt);
    prompt
}

fn copilot_outcome(final_text: String) -> LoopOutcome {
    LoopOutcome {
        final_text,
        iterations: 1,
        usage_total_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        truncated_by_guardrail: false,
        stopped_by_budget: None,
        budget_warning: None,
    }
}

fn copilot_request_error(message: String) -> harxes_core_domain::ports::LlmError {
    let lowercase = message.to_ascii_lowercase();
    let message = if lowercase.contains("subscription")
        || lowercase.contains("entitlement")
        || lowercase.contains("copilot plan")
    {
        format!(
            "{message}. GitHub sign-in remains active; check that this account has Copilot access."
        )
    } else if lowercase.contains("authentication")
        || lowercase.contains("unauthorized")
        || lowercase.contains("not logged in")
        || lowercase.contains("no github token")
    {
        format!("{message}. Sign in with `gh auth login` or use existing Copilot CLI credentials.")
    } else {
        message
    };
    harxes_core_domain::ports::LlmError::Request(message)
}

#[cfg(test)]
mod tests {
    use super::{extract_device_code, process_login_output, LoginUpdate, GH_LOGIN_ARGS};

    #[test]
    fn github_cli_login_uses_browser_auth() {
        assert!(GH_LOGIN_ARGS.contains(&"--web"));
        assert!(GH_LOGIN_ARGS.contains(&"--hostname"));
        assert!(GH_LOGIN_ARGS.contains(&"github.com"));
        assert!(GH_LOGIN_ARGS.contains(&"--git-protocol"));
        assert!(GH_LOGIN_ARGS.contains(&"--skip-ssh-key"));
        assert!(GH_LOGIN_ARGS.contains(&"--clipboard"));
    }

    #[test]
    fn extracts_github_device_code_from_cli_output() {
        assert_eq!(
            extract_device_code("First copy your one-time code: A1B2-C3D4"),
            Some("A1B2-C3D4".into())
        );
        assert_eq!(extract_device_code("No device code here"), None);
    }

    #[test]
    fn publishes_device_code_as_soon_as_gh_outputs_it() {
        let (updates, received) = std::sync::mpsc::channel();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut code_sent = false;

        process_login_output(
            false,
            b"First copy your one-time code: A1B2-C3D4".to_vec(),
            &mut stdout,
            &mut stderr,
            &mut code_sent,
            &updates,
        )
        .unwrap();

        match received.try_recv().unwrap() {
            LoginUpdate::DeviceCode { code, login_url } => {
                assert_eq!(code, "A1B2-C3D4");
                assert_eq!(login_url, "https://github.com/login/device");
            }
            _ => panic!("expected a device-code update"),
        }
        assert!(code_sent);
    }
}
