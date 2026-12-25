//! The user's own commands around tool calls.

use std::path::PathBuf;
use std::sync::Arc;

use harxes_core_domain::ports::{HookRule, HooksConfig, ShellExitStatus, ShellPort};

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

    async fn run(
        &self,
        rule: &HookRule,
        tool: &str,
        arguments: &str,
        event: &str,
    ) -> Result<(), String> {
        const LONGEST: usize = 4_000;
        if !covers_tool(&rule.matcher, tool) {
            return Ok(());
        }
        let mut env = vec![
            ("HARXES_TOOL".to_string(), tool.to_string()),
            ("HARXES_TOOL_ARGS".to_string(), arguments.to_string()),
        ];
        let directory = self.directory.display().to_string();
        let mut command = rule.command.clone();
        if let Some(root) = &rule.plugin {
            let input = self.their_input(tool, arguments, event).to_string();
            env.push(("HARXES_HOOK_INPUT".into(), input));
            env.push(("CLAUDE_PLUGIN_ROOT".into(), root.clone()));
            env.push(("CLAUDE_PROJECT_DIR".into(), directory.clone()));
            command = format!("printf '%s' \"$HARXES_HOOK_INPUT\" | (\n{command}\n)");
        }
        let output = self
            .shell
            .run_command_with_env(&directory, &command, &env)
            .await
            .map_err(|error| error.to_string())?;
        if rule.plugin.is_some() {
            if let Some(reason) = refusal(&output.stdout) {
                return Err(reason.chars().take(LONGEST).collect());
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
            .unwrap_or("it gave no reason")
            .to_string();
        Err(said.chars().take(LONGEST).collect())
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
