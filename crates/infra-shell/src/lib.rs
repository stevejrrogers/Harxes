//! Driven-port adapter (hexagonal infrastructure ring): executes shell
//! commands on the host OS with a configurable timeout.

mod proxy;
mod sandbox;

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use harxes_core_domain::ports::{
    CommandOutput, PermissionDecider, SandboxAccess, ShellError, ShellExitStatus, ShellPort,
};

/// Adapter that spawns the host OS command shell with a timeout.
#[derive(Clone)]
pub struct TokioCommandShell {
    default_timeout: Duration,
    /// Who decides about connections out of the sandbox. None allows none.
    network: Option<Arc<dyn PermissionDecider>>,
    allowed_hosts: proxy::Allowed,
}

impl TokioCommandShell {
    pub fn new(timeout_secs: u64) -> Self {
        Self {
            default_timeout: Duration::from_secs(timeout_secs),
            network: None,
            allowed_hosts: Default::default(),
        }
    }

    /// Let commands in the sandbox connect to the hosts `decider` allows.
    pub fn with_network(mut self, decider: Arc<dyn PermissionDecider>) -> Self {
        self.network = Some(decider);
        self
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
        let proxy = match &self.network {
            Some(decider) if sandbox::CAN_PROXY => {
                proxy::Proxy::start(decider.clone(), self.allowed_hosts.clone()).await
            }
            _ => None,
        };
        let port = proxy.as_ref().map(|proxy| proxy.port);
        let (command, _scratch) = sandbox::command(working_dir, access, port)?;
        let waiting = || {
            let waiting = proxy.as_ref().and_then(|proxy| proxy.waiting.lock().ok());
            waiting.map_or(Duration::ZERO, |waiting| waiting.so_far())
        };
        Some(run(command, self.default_timeout, waiting, working_dir, cmd).await)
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
    run(command, timeout, || Duration::ZERO, working_dir, cmd).await
}

/// Run `cmd` with a shell that takes it as its last argument. The time spent
/// `waiting` for the user does not count.
async fn run(
    mut command: tokio::process::Command,
    timeout: Duration,
    waiting: impl Fn() -> Duration,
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
    let started = Instant::now();
    let output = child.wait_with_output();
    tokio::pin!(output);
    let finished = loop {
        let left = (timeout + waiting()).saturating_sub(started.elapsed());
        if left.is_zero() {
            break None;
        }
        let step = left.min(Duration::from_secs(1));
        if let Ok(output) = tokio::time::timeout(step, &mut output).await {
            break Some(output);
        }
    };
    let output = match finished {
        Some(res) => res.map_err(|e| ShellError::Io(e.to_string()))?,
        None => {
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
