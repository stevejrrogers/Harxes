//! The user's own commands around tool calls.

use std::path::PathBuf;
use std::sync::Arc;

use harxes_core_domain::ports::{CommandOutput, HookRule, HooksConfig, ShellExitStatus, ShellPort};

use serde_json::{json, Value};

use super::patterns::covers_tool;

#[derive(Clone)]
pub struct ToolHooks {
    shell: Arc<dyn ShellPort>,
    directory: PathBuf,
    config: HooksConfig,
}

impl ToolHooks {
    pub fn new(shell: Arc<dyn ShellPort>, directory: PathBuf, config: HooksConfig) -> Self {
        Self {
            shell,
            directory,
            config,
        }
    }

    /// Run what comes before a tool. Returns why it must not run, if so.
    pub async fn before(&self, tool: &str, arguments: &str) -> Option<String> {
        for rule in &self.config.pre_tool {
            if let Err(output) = self.run(rule, tool, arguments, "PreToolUse").await {
                return Some(format!("blocked by pre-tool hook: {output}"));
            }
        }
        None
    }

    /// Run what comes after a tool. Returns what failed, for the model to fix.
    pub async fn after(&self, tool: &str, arguments: &str) -> Option<String> {
        let mut failures = Vec::new();
        for rule in &self.config.post_tool {
            if let Err(output) = self.run(rule, tool, arguments, "PostToolUse").await {
                failures.push(format!("[post-tool hook failed: {output}]"));
            }
        }
        (!failures.is_empty()).then(|| failures.join("\n"))
    }

    /// Run what belongs to a message: `chat_start` when it opens a chat (with
    /// why: startup or compact), then `message`. Returns what they have to
    /// say to the model, or why the message must not be sent.
    pub async fn on_message(
        &self,
        chat: &str,
        prompt: &str,
        opening: Option<&str>,
    ) -> Result<String, String> {
        let (mut said, no_rules) = (Vec::new(), Vec::new());
        let start = opening.map_or(&no_rules, |_| &self.config.chat_start);
        let start = start
            .iter()
            .map(|rule| (rule, "SessionStart", opening.unwrap_or_default()));
        let message = self
            .config
            .message
            .iter()
            .map(|rule| (rule, "UserPromptSubmit", ""));
        for (rule, event, about) in start.chain(message) {
            if !about.is_empty() && !covers_tool(&rule.matcher, about) {
                continue;
            }
            let mut input = json!({
                "hook_event_name": event, "session_id": chat, "cwd": self.directory,
            });
            match event {
                "SessionStart" => input["source"] = about.into(),
                _ => input["prompt"] = prompt.into(),
            }
            let output = match self.run_with_input(rule, &input, Vec::new()).await {
                Ok(output) => output,
                Err(error) => {
                    said.push(format!("[{event} hook failed: {error}]"));
                    continue;
                }
            };
            let stopped = output.exit_status == ShellExitStatus::Failure(2);
            let no = refusal(&output.stdout).or(stopped.then(|| output.stderr.trim().to_string()));
            // A chat that has started cannot be refused.
            match no {
                Some(reason) if event == "UserPromptSubmit" => return Err(clipped(&reason)),
                _ if output.exit_status != ShellExitStatus::Success => continue,
                _ => said.push(context(&output.stdout)),
            }
        }
        said.retain(|text| !text.is_empty());
        Ok(said.join("\n\n"))
    }

    /// Run what comes after a reply. Returns what is still to be done, when a
    /// hook says so. `again` tells it that this already happened.
    pub async fn on_stop(&self, chat: &str, reply: &str, again: bool) -> Option<String> {
        let input = json!({
            "hook_event_name": "Stop", "session_id": chat, "cwd": self.directory,
            "stop_hook_active": again, "last_assistant_message": reply,
        });
        for rule in &self.config.stop {
            let Ok(output) = self.run_with_input(rule, &input, Vec::new()).await else {
                continue;
            };
            let stopped = output.exit_status == ShellExitStatus::Failure(2);
            let more = refusal(&output.stdout);
            let more = more.or(stopped.then(|| output.stderr.trim().to_string()));
            if let Some(more) = more.filter(|more| !more.is_empty()) {
                return Some(clipped(&more));
            }
        }
        None
    }

    /// Run a rule, which reads `input` as Claude Code's hooks do.
    async fn run_with_input(
        &self,
        rule: &HookRule,
        input: &Value,
        mut env: Vec<(String, String)>,
    ) -> Result<CommandOutput, String> {
        let directory = self.directory.display().to_string();
        env.push(("HARXES_HOOK_INPUT".into(), input.to_string()));
        env.push(("CLAUDE_PROJECT_DIR".into(), directory.clone()));
        if let Some(root) = &rule.plugin {
            env.push(("CLAUDE_PLUGIN_ROOT".into(), root.clone()));
        }
        let command = format!(
            "printf '%s' \"$HARXES_HOOK_INPUT\" | (\n{}\n)",
            rule.command
        );
        let output = self.shell.run_command_with_env(&directory, &command, &env);
        output.await.map_err(|error| error.to_string())
    }

    async fn run(
        &self,
        rule: &HookRule,
        tool: &str,
        arguments: &str,
        event: &str,
    ) -> Result<(), String> {
        if !covers_tool(&rule.matcher, tool) {
            return Ok(());
        }
        let env = vec![
            ("HARXES_TOOL".to_string(), tool.to_string()),
            ("HARXES_TOOL_ARGS".to_string(), arguments.to_string()),
        ];
        let output = if rule.plugin.is_some() {
            let input = self.their_input(tool, arguments, event);
            self.run_with_input(rule, &input, env).await?
        } else {
            let directory = self.directory.display().to_string();
            let output = self
                .shell
                .run_command_with_env(&directory, &rule.command, &env);
            output.await.map_err(|error| error.to_string())?
        };
        if rule.plugin.is_some() {
            if let Some(reason) = refusal(&output.stdout) {
                return Err(clipped(&reason));
            }
            // Only 2 means no; anything else is the hook's own trouble.
            if output.exit_status != ShellExitStatus::Failure(2) {
                return Ok(());
            }
        }
        if output.exit_status == ShellExitStatus::Success {
            return Ok(());
        }
        let said = [output.stderr.trim(), output.stdout.trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("it gave no reason");
        Err(clipped(said))
    }

    /// What a hook made for Claude Code reads.
    fn their_input(&self, tool: &str, arguments: &str, event: &str) -> Value {
        let mut input: Value = serde_json::from_str(arguments)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({ "command": arguments }));
        if matches!(tool, "Read" | "Write" | "Edit") {
            if let Some(path) = input["path"].as_str() {
                input["file_path"] = self.directory.join(path).display().to_string().into();
            }
        }
        let name = match tool {
            "Search" => "Grep",
            "Fetch" => "WebFetch",
            other => other,
        };
        json!({ "hook_event_name": event, "cwd": self.directory, "tool_name": name, "tool_input": input })
    }
}

fn clipped(text: &str) -> String {
    text.chars().take(4_000).collect()
}

/// What a hook printed for the model: as text, or in JSON.
fn context(printed: &str) -> String {
    let text = match serde_json::from_str::<Value>(printed.trim()) {
        Ok(answer) if answer.is_object() => {
            let own = answer["hookSpecificOutput"]["additionalContext"].as_str();
            own.unwrap_or_default().to_string()
        }
        _ => printed.trim().to_string(),
    };
    text.chars().take(20_000).collect()
}

/// Why the JSON a hook printed says no, if it does. Asking the user from a
/// hook is not possible here, so that counts as a no.
fn refusal(printed: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(printed.trim()).ok()?;
    let own = &answer["hookSpecificOutput"];
    let no = matches!(
        own["permissionDecision"].as_str(),
        Some("deny" | "ask" | "defer")
    ) || answer["decision"] == "block";
    let reasons = [&own["permissionDecisionReason"], &answer["reason"]];
    let reason = reasons.iter().find_map(|reason| reason.as_str());
    no.then(|| reason.unwrap_or("it gave no reason").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugins_hook_says_no_in_json() {
        let deny = r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no secrets"}}"#;
        assert_eq!(refusal(deny).as_deref(), Some("no secrets"));
        assert_eq!(
            refusal(r#"{"decision":"block","reason":"r"}"#).as_deref(),
            Some("r")
        );
        assert_eq!(
            refusal(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#),
            None
        );
        assert_eq!(refusal("done"), None);
    }
}
