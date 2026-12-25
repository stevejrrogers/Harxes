use async_trait::async_trait;

/// Exit status of a shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellExitStatus {
    Success,
    Failure(i32),
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_status: ShellExitStatus,
}

impl CommandOutput {
    pub fn is_success(&self) -> bool {
        matches!(self.exit_status, ShellExitStatus::Success)
    }
}

#[derive(Debug)]
pub enum ShellError {
    Spawn(String),
    Io(String),
    Timeout,
}

impl std::fmt::Display for ShellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(msg) => write!(f, "failed to spawn command: {msg}"),
            Self::Timeout => write!(f, "command timed out"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for ShellError {}

/// What a command may change while nobody has approved it. The network and the
/// user's own files are out of reach either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAccess {
    ReadOnly,
    WriteProject,
}

/// Driven port (hexagonal): infrastructure implements this by spawning OS
/// processes. Domain/application never touch the process directly.
#[async_trait]
pub trait ShellPort: Send + Sync {
    async fn run_command(&self, working_dir: &str, cmd: &str) -> Result<CommandOutput, ShellError>;

    /// Run with extra environment variables passed as data (never spliced
    /// into the command string). Default ignores the env so existing fakes
    /// keep compiling; real adapters should override.
    async fn run_command_with_env(
        &self,
        working_dir: &str,
        cmd: &str,
        _env: &[(String, String)],
    ) -> Result<CommandOutput, ShellError> {
        self.run_command(working_dir, cmd).await
    }

    /// Run where it can do no harm. None when that is not possible here, and
    /// then nothing has run.
    async fn run_sandboxed(
        &self,
        _working_dir: &str,
        _cmd: &str,
        _access: SandboxAccess,
    ) -> Option<Result<CommandOutput, ShellError>> {
        None
    }
}
