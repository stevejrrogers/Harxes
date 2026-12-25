//! Driven-port adapter (hexagonal infrastructure ring): executes shell
//! commands on the host OS with a configurable timeout.

mod sandbox;

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use harxes_core_domain::ports::{
    CommandOutput, SandboxAccess, ShellError, ShellExitStatus, ShellPort,
};

/// Adapter that spawns the host OS command shell with a timeout.
#[derive(Clone)]
pub struct TokioCommandShell {
    default_timeout: Duration,
}

impl TokioCommandShell {
    pub fn new(timeout_secs: u64) -> Self {
        Self {
            default_timeout: Duration::from_secs(timeout_secs),
        }
    }
}

#[async_trait]
impl ShellPort for TokioCommandShell {
    async fn run_command(&self, working_dir: &str, cmd: &str) -> Result<CommandOutput, ShellError> {
        run_shell(self.default_timeout, working_dir, cmd, &[]).await
    }

    async fn run_command_with_env(
        &self,
        working_dir: &str,
        cmd: &str,
        env: &[(String, String)],
    ) -> Result<CommandOutput, ShellError> {
        run_shell(self.default_timeout, working_dir, cmd, env).await
    }

    async fn run_sandboxed(
        &self,
        working_dir: &str,
        cmd: &str,
        access: SandboxAccess,
    ) -> Option<Result<CommandOutput, ShellError>> {
        let (command, _scratch) = sandbox::command(working_dir, access)?;
        Some(run(command, self.default_timeout, working_dir, cmd).await)
    }
}

async fn run_shell(
    timeout: Duration,
    working_dir: &str,
    cmd: &str,
    env: &[(String, String)],
) -> Result<CommandOutput, ShellError> {
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("cmd.exe");
        command.arg("/C");
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.arg("-c");
        command
    };
    for (k, v) in env {
        command.env(k, v);
    }
    run(command, timeout, working_dir, cmd).await
}

/// Run `cmd` with a shell that takes it as its last argument.
async fn run(
    mut command: tokio::process::Command,
    timeout: Duration,
    working_dir: &str,
    cmd: &str,
) -> Result<CommandOutput, ShellError> {
    // Run in its own process group so a timeout can kill the whole tree,
    // not just /bin/sh.
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .arg(cmd)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ShellError::Spawn(e.to_string()))?;

    #[cfg(unix)]
    let pgid = child.id();
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(res) => res.map_err(|e| ShellError::Io(e.to_string()))?,
        Err(_) => {
            // Kill the whole process group; kill_on_drop only reaps the shell.
            #[cfg(unix)]
            if let Some(pid) = pgid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            return Err(ShellError::Timeout);
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let exit_status = match output.status.code() {
        Some(0) => ShellExitStatus::Success,
        Some(c) => ShellExitStatus::Failure(c),
        None => ShellExitStatus::Failure(-1),
    };
    Ok(CommandOutput {
        stdout,
        stderr,
        exit_status,
    })
}
