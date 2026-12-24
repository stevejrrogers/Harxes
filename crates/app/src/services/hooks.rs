//! The user's own commands around tool calls.

use std::path::PathBuf;
use std::sync::Arc;

use harxes_core_domain::ports::{HookRule, HooksConfig, ShellExitStatus, ShellPort};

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
            if let Err(output) = self.run(rule, tool, arguments).await {
                return Some(format!("blocked by pre-tool hook: {output}"));
            }
        }
        None
    }

    /// Run what comes after a tool. Returns what failed, for the model to fix.
    pub async fn after(&self, tool: &str, arguments: &str) -> Option<String> {
        let mut failures = Vec::new();
        for rule in &self.config.post_tool {
            if let Err(output) = self.run(rule, tool, arguments).await {
                failures.push(format!("[post-tool hook failed: {output}]"));
            }
        }
        (!failures.is_empty()).then(|| failures.join("\n"))
    }

    async fn run(&self, rule: &HookRule, tool: &str, arguments: &str) -> Result<(), String> {
        const LONGEST: usize = 4_000;
        if !covers_tool(&rule.matcher, tool) {
            return Ok(());
        }
        let env = [
            ("HARXES_TOOL".to_string(), tool.to_string()),
            ("HARXES_TOOL_ARGS".to_string(), arguments.to_string()),
        ];
        let directory = self.directory.display().to_string();
        let output = self
            .shell
            .run_command_with_env(&directory, &rule.command, &env)
            .await
            .map_err(|error| error.to_string())?;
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
}
