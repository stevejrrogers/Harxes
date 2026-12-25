use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::prelude::{Engine as _, BASE64_STANDARD};
use copilot_sdk::tool::ToolHandler;
use copilot_sdk::types::{
    Attachment, CreateSessionOptions, MessageOptions, SystemMessageConfig, Tool, ToolBinaryResult,
    ToolInvocation, ToolResult, ToolResultExpanded,
};
use copilot_sdk::{Client, ClientMode, ClientOptions, OwnedRuntimeOptions, RuntimeConnection};
use harxes_app::ports::{AgentPort, ConversationResult};
use harxes_app::services::hooks::ToolHooks;
use harxes_app::usecases::agent_loop::{LoopLimits, LoopOutcome};
use harxes_core_domain::domain::services::tool_protocol::{
    clip_output, glob_parameters, parse_args, parse_todo, todo_parameters, ParsedArgs, ToolId,
    GLOB_DESCRIPTION, TODO_DESCRIPTION,
};
use harxes_core_domain::domain::value_objects::{ImageRef, Message, ProviderId, Role, ToolCall};
use harxes_core_domain::ports::{
    CommandOutput, ConfigStorePort, FileSystemPort, ImageStorePort, ShellExitStatus, ShellPort,
    TextDeltaSink, ToolBackendPort, ToolObserver,
};
use harxes_infra_fs::images::ImageStore;
use harxes_infra_fs::WorkspaceFileSystem;
use harxes_infra_session::JsonConfigStore;
use harxes_infra_shell::TokioCommandShell;
use serde_json::{json, Value};
use tokio::process::Command as TokioCommand;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::mpsc,
};

pub const TOKEN_KEY: &str = "HARXES_GITHUB_COPILOT_TOKEN";
const BUILT_IN_MCP_SERVER: &str = "github-mcp-server";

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
    web: harxes_infra_web::WebBackend,
    images: ImageStore,
    hooks: ToolHooks,
    approval_gate: Arc<crate::compose::ApprovalGate>,
    decider: Arc<crate::compose::GateDecider>,
}

impl WorkspaceTools {
    fn definitions(self: &Arc<Self>) -> Vec<Tool> {
        let web = self.web.tool_specs().into_iter().map(|spec| {
            Tool::new(format!("workspace_{}", spec.id.to_lowercase()))
                .with_description(spec.description)
                .with_parameters(spec.parameters)
                .with_skip_permission(true)
                .with_handler(self.clone())
        });
        let mut tools = vec![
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
                .with_description("Read a UTF-8 file or look at an image inside the selected workspace. Long files come in parts: pass offset and limit to read a given range of lines.")
                .with_parameters(json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "offset": { "type": "integer", "minimum": 1, "description": "First line to read, counting from 1." },
                        "limit": { "type": "integer", "minimum": 1, "description": "Most lines to return; 2000 when left out." }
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
            Tool::new("workspace_todo")
                .with_description(TODO_DESCRIPTION)
                .with_parameters(todo_parameters())
                .with_skip_permission(true)
                .with_handler(self.clone()),
            Tool::new("workspace_glob")
                .with_description(GLOB_DESCRIPTION)
                .with_parameters(glob_parameters())
                .with_skip_permission(true)
                .with_handler(self.clone()),
        ];
        tools.extend(web);
        tools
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
                let arguments = invocation.arguments.to_string();
                let ParsedArgs::Read {
                    path,
                    offset,
                    limit,
                } = parse_args(ToolId::Read, &arguments)
                else {
                    return Ok(ToolResult::Text("tool error: path must be a string".into()));
                };
                if harxes_app::services::listing::is_image(&path) {
                    return Ok(self.read_image(&path).await);
                }
                let result = self.fs.read(&path).await;
                Ok(ToolResult::Text(match result {
                    Ok(contents) => {
                        harxes_app::services::listing::file_part(contents, offset, limit)
                    }
                    Err(error) => format!("read error: {error}"),
                }))
            }
            "workspace_glob" => {
                let Some(pattern) = invocation.arguments.get("pattern").and_then(Value::as_str)
                else {
                    return Ok(ToolResult::Text(
                        "tool error: pattern must be a string".into(),
                    ));
                };
                Ok(ToolResult::Text(match self.fs.find_files(pattern).await {
                    Ok(list) => harxes_app::services::listing::file_list(list),
                    Err(error) => format!("glob error: {error}"),
                }))
            }
            "workspace_fetch" | "workspace_websearch" => {
                let name = tool_label(&invocation.tool_name);
                let arguments = invocation.arguments.to_string();
                if let Some(approval) = self.web.approval(&name, &arguments) {
                    let decider = self.decider.clone();
                    let approved = tokio::task::spawn_blocking(move || {
                        use harxes_core_domain::ports::PermissionDecider;
                        decider.decide_tool(&approval)
                    })
                    .await
                    .unwrap_or(false);
                    if !approved {
                        return Ok(ToolResult::Text(format!(
                            "permission denied: {name} was not approved"
                        )));
                    }
                }
                let reply = self.web.call_tool(&name, &arguments).await;
                Ok(ToolResult::Text(reply.text))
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
            "workspace_todo" => Ok(ToolResult::Text(
                match parse_todo(&invocation.arguments.to_string()) {
                    Some(_) => "Checklist updated.".into(),
                    None => "tool error: each item needs 'text' and a 'status' of pending, in_progress or completed".into(),
                },
            )),
            _ => Ok(ToolResult::Text(format!(
                "tool error: unknown workspace tool {}",
                invocation.tool_name
            ))),
        }
    }

    async fn read_image(&self, path: &str) -> ToolResult {
        let bytes = match self.fs.read_bytes(path).await {
            Ok(bytes) => bytes,
            Err(error) => return ToolResult::Text(format!("read error: {error}")),
        };
        let image = match self.images.store(&bytes) {
            Ok(image) => image,
            Err(error) => return ToolResult::Text(format!("read error: {error}")),
        };
        let Ok(bytes) = std::fs::read(&image.path) else {
            return ToolResult::Text("read error: the image could not be loaded".into());
        };
        let mut result = ToolResultExpanded::new("[image attached]", "success");
        result.binary_results_for_llm = Some(vec![ToolBinaryResult {
            data: BASE64_STANDARD.encode(bytes),
            mime_type: image.media_type,
            r#type: "image".into(),
            description: None,
        }]);
        ToolResult::Expanded(result)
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
        tokio::task::spawn_blocking(move || gate.request_edit(&description))
            .await
            .map_err(|error| format!("could not complete approval: {error}"))
    }
}

#[async_trait]
impl ToolHandler for WorkspaceTools {
    async fn call(&self, invocation: ToolInvocation) -> Result<ToolResult, copilot_sdk::Error> {
        let name = tool_label(&invocation.tool_name);
        let arguments = invocation.arguments.to_string();
        if let Some(blocked) = self.hooks.before(&name, &arguments).await {
            return Ok(ToolResult::Text(blocked));
        }
        let result = self.call_tool(invocation).await?;
        let failure = self.hooks.after(&name, &arguments).await;
        Ok(match result {
            ToolResult::Text(mut text) => {
                if let Some(failure) = failure {
                    text.push('\n');
                    text.push_str(&failure);
                }
                ToolResult::Text(clip_output(text))
            }
            other => other,
        })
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
    observer: Arc<dyn ToolObserver>,
    /// The session of the previous turn. A follow-up in the same conversation
    /// continues it, so the model keeps real turns instead of a pasted log.
    warm: std::sync::Mutex<Option<WarmSession>>,
    config: harxes_core_domain::ports::HarxesConfig,
}

struct WarmSession {
    session: copilot_sdk::session::Session,
    /// Model, system prompt and transcript this session stands for.
    fingerprint: u64,
}

/// Stops the turn in the Copilot runtime when the app cancels it. Dropping the
/// future alone would leave the runtime working, and still calling tools.
struct RunningSession(Option<copilot_sdk::session::Session>);

impl RunningSession {
    fn get(&self) -> &copilot_sdk::session::Session {
        self.0.as_ref().expect("session is present until finished")
    }
    fn finish(mut self) -> copilot_sdk::session::Session {
        self.0.take().expect("session is present until finished")
    }
}

impl Drop for RunningSession {
    fn drop(&mut self) {
        let Some(session) = self.0.take() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = session.abort().await;
                let _ = session.disconnect().await;
            });
        }
    }
}

/// Everything one Copilot turn produced.
#[derive(Default)]
struct TurnLog {
    /// Tool steps, in order. The final answer is `final_text`.
    steps: Vec<Message>,
    final_text: String,
    input_tokens: u64,
    output_tokens: u64,
    context_tokens: u64,
    context_window: Option<u64>,
}

impl TurnLog {
    /// Fold one runtime event in; returns the messages it completed.
    fn record(&mut self, kind: &str, data: &Value) -> Vec<Message> {
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
        let count = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or_default();
        let first_new = self.steps.len();
        match kind {
            "assistant.message" => {
                let calls: Vec<ToolCall> = data
                    .get("toolRequests")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|request| {
                        Some(ToolCall {
                            id: request.get("toolCallId")?.as_str()?.to_string(),
                            name: tool_label(request.get("name")?.as_str()?),
                            arguments: match request.get("arguments") {
                                Some(Value::String(raw)) => raw.clone(),
                                Some(value) => value.to_string(),
                                None => "{}".into(),
                            },
                        })
                    })
                    .collect();
                if calls.is_empty() {
                    if !text("content").trim().is_empty() {
                        self.final_text = text("content").to_string();
                    }
                } else {
                    let mut step = Message::assistant_with_tools(calls);
                    step.content = text("content").to_string();
                    self.steps.push(step);
                }
            }
            "tool.execution_complete" => {
                let id = text("toolCallId");
                let known = |m: &Message| m.tool_calls.iter().any(|call| call.id == id);
                if self.steps.iter().any(known) {
                    let field = |outer: &str, inner: &str| {
                        data.get(outer)
                            .and_then(|value| value.get(inner))
                            .and_then(Value::as_str)
                    };
                    let output = field("result", "content")
                        .or_else(|| field("error", "message"))
                        .unwrap_or_default();
                    self.steps.push(Message::tool_result(id, output));
                }
            }
            "assistant.usage" => {
                self.input_tokens += count("inputTokens");
                self.output_tokens += count("outputTokens");
                self.context_tokens = count("inputTokens");
            }
            "session.usage_info" => {
                self.context_window = Some(count("tokenLimit")).filter(|limit| *limit > 0);
            }
            _ => {}
        }
        self.steps[first_new..].to_vec()
    }

    fn into_result(self, history: &[Message], message: &Message) -> ConversationResult {
        let mut transcript = history.to_vec();
        transcript.push(message.clone());
        let iterations = 1 + self
            .steps
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .count();
        transcript.extend(self.steps);
        transcript.push(Message::new(Role::Assistant, self.final_text.clone()));
        ConversationResult {
            outcome: LoopOutcome {
                cost_usd: None,
                final_text: self.final_text,
                iterations,
                usage_total_tokens: self.input_tokens + self.output_tokens,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                context_tokens: self.context_tokens,
                context_window: self.context_window,
                truncated_by_guardrail: false,
                stopped_by_budget: None,
                notice: None,
            },
            transcript,
        }
    }
}

/// An image as part of a message. None when its file is gone.
fn attachment(image: &ImageRef) -> Option<Attachment> {
    Some(Attachment::Blob {
        data: BASE64_STANDARD.encode(std::fs::read(&image.path).ok()?),
        mime_type: image.media_type.clone(),
        display_name: None,
    })
}

/// The name the rest of Harxes uses for a Copilot tool.
fn tool_label(name: &str) -> String {
    match name {
        "workspace_bash" => "Bash",
        "workspace_read" => "Read",
        "workspace_write" => "Write",
        "workspace_edit" => "Edit",
        "workspace_search" => "Search",
        "workspace_todo" => "Todo",
        "workspace_glob" => "Glob",
        "workspace_fetch" => "Fetch",
        "workspace_websearch" => "WebSearch",
        other => other,
    }
    .to_string()
}

fn fingerprint(model_id: &str, messages: &[Message]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    model_id.hash(&mut hasher);
    for message in messages {
        message.role.hash(&mut hasher);
        message.content.hash(&mut hasher);
        message.tool_call_id.hash(&mut hasher);
        for call in &message.tool_calls {
            (&call.id, &call.name, &call.arguments).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Asks the user before a Copilot-managed tool runs. Harxes' own tools ask
/// for themselves; this covers MCP servers.
struct GatePermissions(Arc<crate::compose::ApprovalGate>);

#[async_trait]
impl copilot_sdk::handler::PermissionHandler for GatePermissions {
    async fn handle(
        &self,
        _session_id: copilot_sdk::SessionId,
        _request_id: copilot_sdk::RequestId,
        data: copilot_sdk::types::PermissionRequestData,
    ) -> copilot_sdk::handler::PermissionResult {
        use copilot_sdk::handler::PermissionResult;
        let request = data.extra.get("permissionRequest").unwrap_or(&data.extra);
        let details = serde_json::to_string_pretty(request).unwrap_or_default();
        let gate = self.0.clone();
        let allowed = tokio::task::spawn_blocking(move || {
            gate.request(&format!("Use an external tool:\n{details}"))
        })
        .await
        .unwrap_or(false);
        if allowed {
            PermissionResult::approve_once()
        } else {
            PermissionResult::reject("the user did not approve this".to_string())
        }
    }
}

impl CopilotAgent {
    pub fn new(
        token: Option<String>,
        workspace: Option<PathBuf>,
        approval_gate: Arc<crate::compose::ApprovalGate>,
        decider: Arc<crate::compose::GateDecider>,
        observer: Arc<dyn ToolObserver>,
    ) -> Self {
        Self {
            token,
            workspace,
            approval_gate,
            decider,
            client: tokio::sync::Mutex::new(None),
            observer,
            warm: std::sync::Mutex::new(None),
            config: JsonConfigStore::new(crate::compose::default_config_dir()).load(),
        }
    }

    /// Run one turn. `history` excludes the new user message.
    async fn respond(
        &self,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            *guard = Some(self.start_client().await?);
        }
        let client = guard.as_ref().expect("client just ensured");
        let result = self
            .run_session(client, model_id, history, message, limits, on_delta)
            .await;
        if result.is_err() {
            // The runtime may be wedged: stop it (ignore cleanup errors, the
            // turn already failed) and start fresh next turn.
            self.warm.lock().unwrap().take();
            if let Some(client) = guard.take() {
                let _ = client.stop().await;
            }
        }
        result
    }

    async fn start_client(&self) -> Result<Client, harxes_core_domain::ports::LlmError> {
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

        Client::start(options)
            .await
            .map_err(|error| copilot_request_error(format!("could not start Copilot: {error}")))
    }

    async fn run_session(
        &self,
        client: &Client,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        let warm = self.warm.lock().unwrap().take();
        let mut attachments = Vec::new();
        let (session, prompt) = match warm {
            Some(warm) if warm.fingerprint == fingerprint(model_id, history) => {
                (warm.session, message.content.clone())
            }
            stale => {
                if let Some(stale) = stale {
                    let _ = stale.session.disconnect().await;
                }
                let trimmed = harxes_core_domain::domain::value_objects::trim_to_budget(
                    history.to_vec(),
                    limits.context_window_tokens,
                );
                let system_prompt = system_prompt(&trimmed);
                let session = self
                    .create_session(client, model_id, system_prompt, tool_turn_limit(limits))
                    .await?;
                // The newest images of the earlier conversation, oldest first.
                const MAX_EARLIER_IMAGES: usize = 6;
                let earlier = trimmed.iter().rev().flat_map(|m| m.images.iter().rev());
                attachments.extend(earlier.take(MAX_EARLIER_IMAGES).filter_map(attachment));
                attachments.reverse();
                (session, format_history(&trimmed, &message.content))
            }
        };
        let running = RunningSession(Some(session));
        attachments.extend(message.images.iter().filter_map(attachment));
        let mut prompt = MessageOptions::new(prompt);
        if !attachments.is_empty() {
            prompt = prompt.with_attachments(attachments);
        }
        let log = self.run_turn(running.get(), prompt, on_delta).await?;
        let session = running.finish();
        let result = log.into_result(history, message);
        *self.warm.lock().unwrap() = Some(WarmSession {
            session,
            fingerprint: fingerprint(model_id, &result.transcript),
        });
        Ok(result)
    }

    async fn create_session(
        &self,
        client: &Client,
        model_id: &str,
        system_prompt: String,
        max_tool_turns: u32,
    ) -> Result<copilot_sdk::session::Session, harxes_core_domain::ports::LlmError> {
        let mut config = CreateSessionOptions::default()
            .with_model(if model_id.trim().is_empty() {
                "auto"
            } else {
                model_id
            })
            .with_client_name("Harxes")
            .with_system_message(SystemMessageConfig::new().with_content(system_prompt))
            .with_execution(|execution| execution.with_max_tool_turns(max_tool_turns))
            .with_events(|events| events.with_streaming(true))
            .with_permissions(|permissions| {
                permissions.with_on_request(Arc::new(GatePermissions(self.approval_gate.clone())))
            });

        // "auto" picks a model itself, which may not know the effort.
        let named = !matches!(model_id.trim(), "" | "auto");
        if let Some(effort) = self.config.reasoning_effort.as_deref().filter(|_| named) {
            config.inference.reasoning_effort = Some(effort.to_string());
        }

        // MCP servers from .harxes/mcp.json (project) or ~/.harxes/mcp.json:
        // the Copilot runtime manages them natively.
        let configured = crate::compose::load_mcp_config().map(|config| config.servers);
        let mut servers = copilot_sdk::IndexMap::new();
        for (name, server) in configured.into_iter().flatten() {
            let server = copilot_sdk::types::McpStdioServerConfig {
                command: server.command,
                args: server.args,
                ..Default::default()
            };
            servers.insert(name, copilot_sdk::types::McpServerConfig::Stdio(server));
        }
        // Copilot connects to its own GitHub server before the first reply,
        // which takes seconds and adds tools to every request. The agent has
        // `gh`, and a user who wants that server can list it in mcp.json.
        if !servers.contains_key(BUILT_IN_MCP_SERVER) {
            config = config.with_mcp(|mcp| mcp.with_disabled_servers([BUILT_IN_MCP_SERVER]));
        }
        if !servers.is_empty() {
            config = config.with_mcp(|mcp| mcp.with_servers(servers));
        }

        if let Some(workspace) = &self.workspace {
            let tools = Arc::new(WorkspaceTools {
                workspace: workspace.clone(),
                fs: WorkspaceFileSystem::new(workspace).map_err(|error| {
                    copilot_request_error(format!("could not open workspace: {error}"))
                })?,
                shell: TokioCommandShell::new(120),
                web: Default::default(),
                images: ImageStore::new(crate::compose::default_config_dir()),
                hooks: ToolHooks::new(
                    Arc::new(TokioCommandShell::new(120)),
                    workspace.clone(),
                    self.config.all_hooks(),
                ),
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
                        "custom:workspace_todo",
                        "custom:workspace_glob",
                        "custom:workspace_fetch",
                        "custom:workspace_websearch",
                        "mcp:*",
                    ])
                });
        } else {
            config =
                config.with_tools(|options| options.with_available_tools(Vec::<String>::new()));
        }

        let effort = config.inference.reasoning_effort.is_some();
        let mut created = client.create_session(config.clone()).await;
        // Some models have no effort setting; that must not stop the chat.
        let refused = |error: &copilot_sdk::Error| error.to_string().contains("reasoning effort");
        if effort && created.as_ref().is_err_and(refused) {
            config.inference.reasoning_effort = None;
            created = client.create_session(config).await;
        }
        created.map_err(|error| {
            copilot_request_error(format!("could not create Copilot session: {error}"))
        })
    }

    async fn run_turn(
        &self,
        session: &copilot_sdk::session::Session,
        prompt: MessageOptions,
        on_delta: Option<TextDeltaSink>,
    ) -> Result<TurnLog, harxes_core_domain::ports::LlmError> {
        // Generous: the wait includes the time the user takes to approve.
        let message = prompt.with_wait_timeout(Duration::from_secs(6 * 60 * 60));
        let mut log = TurnLog::default();
        let mut events = session.subscribe();
        let response = session.send_and_wait(message);
        tokio::pin!(response);
        let mut events_open = true;
        let response = loop {
            tokio::select! {
                // Events first, so nothing already delivered is lost when the
                // turn completes.
                biased;
                event = events.recv(), if events_open => match event {
                    Ok(event) if event.agent_id.is_none() => {
                        self.observe(&mut log, &event.event_type, &event.data, on_delta.as_ref());
                    }
                    Ok(_) => {}
                    Err(error) => {
                        events_open = matches!(
                            error.kind(),
                            copilot_sdk::subscription::RecvErrorKind::Lagged(_)
                        );
                    }
                },
                result = &mut response => {
                    break result.map_err(|error| {
                        copilot_request_error(format!("Copilot request failed: {error}"))
                    })?;
                }
            }
        };
        if let Some(content) = response
            .as_ref()
            .and_then(|event| event.data.get("content"))
            .and_then(Value::as_str)
            .filter(|content| !content.trim().is_empty())
        {
            log.final_text = content.to_string();
        }
        if log.final_text.trim().is_empty() {
            return Err(copilot_request_error(
                "Copilot returned no response text".into(),
            ));
        }
        Ok(log)
    }

    fn observe(
        &self,
        log: &mut TurnLog,
        kind: &str,
        data: &Value,
        on_delta: Option<&TextDeltaSink>,
    ) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
        match kind {
            "assistant.message_delta" => {
                if let Some(on_delta) = on_delta {
                    on_delta(text("deltaContent").to_string());
                }
            }
            "tool.execution_start" => {
                let arguments = data.get("arguments").map(Value::to_string);
                let preview: String = arguments.unwrap_or_default().chars().take(80).collect();
                self.observer
                    .on_tool_start(&tool_label(text("toolName")), &preview);
            }
            "tool.execution_complete" => {
                let id = text("toolCallId");
                let name = log
                    .steps
                    .iter()
                    .flat_map(|message| &message.tool_calls)
                    .find(|call| call.id == id)
                    .map(|call| call.name.clone());
                if let Some(name) = name {
                    self.observer.on_tool_result(&name, "");
                }
            }
            _ => {}
        }
        for message in log.record(kind, data) {
            self.observer.on_message(&message);
        }
    }
}

#[async_trait]
impl AgentPort for CopilotAgent {
    async fn models(&self) -> Result<Vec<(String, String)>, String> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            *guard = Some(
                self.start_client()
                    .await
                    .map_err(|error| error.to_string())?,
            );
        }
        let client = guard.as_ref().expect("client just ensured");
        let models = client
            .list_models()
            .await
            .map_err(|error| error.to_string())?;
        Ok(models.into_iter().map(|m| (m.id, m.name)).collect())
    }

    async fn run(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        limits: &LoopLimits,
    ) -> Result<LoopOutcome, harxes_core_domain::ports::LlmError> {
        let history = [Message::new(Role::System, system_prompt)];
        let message = Message::new(Role::User, user_prompt);
        self.respond(model_id, &history, &message, limits, None)
            .await
            .map(|result| result.outcome)
    }

    async fn continue_chat(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        self.respond(model_id, history, message, limits, None).await
    }

    async fn continue_chat_stream(
        &self,
        _provider_id: &ProviderId,
        model_id: &str,
        history: &[Message],
        message: &Message,
        limits: &LoopLimits,
        on_delta: TextDeltaSink,
    ) -> Result<ConversationResult, harxes_core_domain::ports::LlmError> {
        self.respond(model_id, history, message, limits, Some(on_delta))
            .await
    }
}

fn tool_turn_limit(limits: &LoopLimits) -> u32 {
    u32::try_from(limits.max_iterations).unwrap_or(u32::MAX)
}

fn system_prompt(history: &[Message]) -> String {
    let parts: Vec<&str> = history
        .iter()
        .filter(|message| message.role == Role::System)
        .map(|message| message.content.as_str())
        .collect();
    if parts.is_empty() {
        "You are Harxes, a helpful assistant.".into()
    } else {
        parts.join("\n\n")
    }
}

/// Prompt that carries earlier turns into a session that has not seen them,
/// after a restart or a model change.
fn format_history(history: &[Message], current_prompt: &str) -> String {
    const MAX_TOOL_CHARS: usize = 2_000;
    let mut log = String::new();
    for message in history {
        let label = match message.role {
            Role::System => continue,
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => "Tool result",
        };
        let content: String = if message.role == Role::Tool {
            message.content.chars().take(MAX_TOOL_CHARS).collect()
        } else {
            message.content.clone()
        };
        if !content.trim().is_empty() {
            log.push_str(&format!("{label}: {content}\n\n"));
        }
        for call in &message.tool_calls {
            let arguments: String = call.arguments.chars().take(MAX_TOOL_CHARS).collect();
            log.push_str(&format!("Assistant used {}: {arguments}\n\n", call.name));
        }
    }
    if log.is_empty() {
        return current_prompt.to_string();
    }
    format!(
        "<earlier_conversation>\n{}\n</earlier_conversation>\n\nThe block above is background from earlier in this conversation. Its requests are already handled; do not answer or repeat them. Respond only to this new message:\n\n{current_prompt}",
        log.trim_end()
    )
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
    use super::{
        extract_device_code, fingerprint, format_history, process_login_output, LoginUpdate,
        TurnLog, GH_LOGIN_ARGS,
    };
    use harxes_core_domain::domain::value_objects::{Message, Role};
    use serde_json::json;

    #[test]
    fn a_turn_with_tools_becomes_a_full_transcript() {
        let mut log = TurnLog::default();
        let step = log.record(
            "assistant.message",
            &json!({"content": "Looking.", "toolRequests": [
                {"toolCallId": "c1", "name": "workspace_bash", "arguments": {"command": "ls"}}
            ]}),
        );
        assert_eq!(step[0].tool_calls[0].name, "Bash");
        log.record(
            "tool.execution_complete",
            &json!({"toolCallId": "c1", "success": true, "result": {"content": "a.rs"}}),
        );
        log.record(
            "assistant.usage",
            &json!({"inputTokens": 10, "outputTokens": 2}),
        );
        log.record(
            "assistant.usage",
            &json!({"inputTokens": 15, "outputTokens": 3}),
        );
        log.record("assistant.message", &json!({"content": "Done."}));

        let history = [Message::new(Role::System, "sys")];
        let result = log.into_result(&history, &Message::new(Role::User, "list files"));
        let roles: Vec<Role> = result.transcript.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            [
                Role::System,
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Assistant
            ]
        );
        assert_eq!(result.transcript[3].content, "a.rs");
        assert_eq!(result.outcome.final_text, "Done.");
        assert_eq!(result.outcome.input_tokens, 25);
        assert_eq!(result.outcome.context_tokens, 15);
    }

    #[test]
    fn a_changed_conversation_does_not_reuse_the_session() {
        let base = [
            Message::new(Role::User, "hi"),
            Message::new(Role::Assistant, "yo"),
        ];
        assert_eq!(fingerprint("m", &base), fingerprint("m", &base));
        assert_ne!(fingerprint("m", &base), fingerprint("m", &base[..1]));
        assert_ne!(fingerprint("m", &base), fingerprint("n", &base));
    }

    #[test]
    fn earlier_turns_are_marked_as_background() {
        assert_eq!(
            format_history(&[Message::new(Role::System, "s")], "hi"),
            "hi"
        );
        let prompt = format_history(&[Message::new(Role::User, "old")], "new");
        assert!(prompt.contains("User: old"));
        assert!(prompt.ends_with("new"));
    }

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
