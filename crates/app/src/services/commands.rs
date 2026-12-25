//! Runs a shell command under the user's permissions: tried in a sandbox
//! first where that is allowed, and asked about when it needs more.

use harxes_core_domain::ports::{
    CommandOutput, PermissionDecider, SandboxAccess, ShellExitStatus, ShellPort,
};

/// What programs print when the sandbox stops them.
const STOPPED: [&str; 13] = [
    "operation not permitted",
    "read-only file system",
    "permission denied",
    "could not resolve host",
    "couldn't resolve host",
    "name or service not known",
    "nodename nor servname",
    "temporary failure in name resolution",
    "network is unreachable",
    "failed to lookup address",
    "enotfound",
    "eperm",
    "bwrap: ",
];

fn was_stopped(output: &CommandOutput) -> bool {
    let printed = format!("{}\n{}", output.stderr, output.stdout).to_lowercase();
    STOPPED.iter().any(|words| printed.contains(words))
}

/// The result as the model reads it.
pub async fn run(
    shell: &dyn ShellPort,
    decider: Option<&dyn PermissionDecider>,
    folder: &str,
    command: &str,
    unrestricted: bool,
) -> String {
    let access = decider
        .filter(|_| !unrestricted)
        .and_then(|decider| decider.sandbox(command));
    if let Some(access) = access {
        if let Some(tried) = shell.run_sandboxed(folder, command, access).await {
            let output = match tried {
                Ok(output) => output,
                Err(error) => return format!("shell error {error}"),
            };
            if !was_stopped(&output) {
                return shown(&output, note(&output, access));
            }
            // Nothing has changed yet, so it can simply run again. With write
            // access it may have done half its work, and the model must decide.
            if access == SandboxAccess::WriteProject {
                return shown(&output, note(&output, access));
            }
        }
    }
    match decider {
        Some(decider) if decider.decide_bash(command) => {}
        Some(_) => return format!("permission denied: '{command}' was not approved"),
        // Fail closed: approval required but nobody can grant it.
        None => {
            return format!(
                "permission required: '{command}' needs approval but no approver is attached"
            )
        }
    }
    run_freely(shell, folder, command).await
}

pub async fn run_freely(shell: &dyn ShellPort, folder: &str, command: &str) -> String {
    match shell.run_command(folder, command).await {
        Ok(output) => shown(&output, None),
        Err(error) => format!("shell error {error}"),
    }
}

fn note(output: &CommandOutput, access: SandboxAccess) -> Option<&'static str> {
    if output.is_success() && !was_stopped(output) {
        return None;
    }
    Some(match access {
        SandboxAccess::ReadOnly => "[ran in a sandbox: network only through the proxy in HTTPS_PROXY, nothing can be written. If that is why it failed, run it again with unrestricted: true]",
        SandboxAccess::WriteProject => "[ran in a sandbox: network only through the proxy in HTTPS_PROXY, writes only inside the project. If that is why it failed, run it again with unrestricted: true; what it already did stays done]",
    })
}

fn shown(output: &CommandOutput, note: Option<&str>) -> String {
    let code = match output.exit_status {
        ShellExitStatus::Success => 0,
        ShellExitStatus::Failure(code) => code,
    };
    let (stdout, stderr) = (output.stdout.trim(), output.stderr.trim());
    let note = note.map(|note| format!("\n{note}")).unwrap_or_default();
    format!("exit={code} stdout={stdout} stderr={stderr}{note}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use harxes_core_domain::ports::ShellError;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        sandboxed: &'static str,
        available: bool,
        access: Option<SandboxAccess>,
        allow: bool,
        log: Mutex<Vec<&'static str>>,
    }

    impl Fake {
        fn note(&self, what: &'static str) {
            self.log.lock().unwrap().push(what);
        }
    }

    fn output(stderr: &str) -> CommandOutput {
        CommandOutput {
            stdout: String::new(),
            stderr: stderr.into(),
            exit_status: if stderr.is_empty() {
                ShellExitStatus::Success
            } else {
                ShellExitStatus::Failure(1)
            },
        }
    }

    #[async_trait::async_trait]
    impl ShellPort for Fake {
        async fn run_command(&self, _: &str, _: &str) -> Result<CommandOutput, ShellError> {
            self.note("free");
            Ok(output(""))
        }
        async fn run_sandboxed(
            &self,
            _: &str,
            _: &str,
            _: SandboxAccess,
        ) -> Option<Result<CommandOutput, ShellError>> {
            self.available.then(|| {
                self.note("sandbox");
                Ok(output(self.sandboxed))
            })
        }
    }

    impl PermissionDecider for Fake {
        fn decide_write(&self, _: &str) -> bool {
            false
        }
        fn decide_bash(&self, _: &str) -> bool {
            self.note("ask");
            self.allow
        }
        fn sandbox(&self, _: &str) -> Option<SandboxAccess> {
            self.access
        }
    }

    async fn steps(fake: Fake, unrestricted: bool) -> (Vec<&'static str>, String) {
        let result = run(&fake, Some(&fake), ".", "x", unrestricted).await;
        (fake.log.into_inner().unwrap(), result)
    }

    #[tokio::test]
    async fn asks_only_when_the_sandbox_is_too_small() {
        let read = Some(SandboxAccess::ReadOnly);
        let fake = |sandboxed, access| Fake {
            sandboxed,
            access,
            available: true,
            allow: true,
            ..Fake::default()
        };
        assert_eq!(steps(fake("", read), false).await.0, ["sandbox"]);
        // A failure of its own is a result, not a reason to ask.
        let (log, result) = steps(fake("3 tests failed", read), false).await;
        assert_eq!(log, ["sandbox"]);
        assert!(result.contains("unrestricted: true"));
        let stopped = "touch: x: Operation not permitted";
        assert_eq!(
            steps(fake(stopped, read), false).await.0,
            ["sandbox", "ask", "free"]
        );
        // It may have written something, so it must not run twice by itself.
        let write = Some(SandboxAccess::WriteProject);
        assert_eq!(steps(fake(stopped, write), false).await.0, ["sandbox"]);
        assert_eq!(steps(fake("", read), true).await.0, ["ask", "free"]);
        assert_eq!(steps(fake("", None), false).await.0, ["ask", "free"]);

        let mut none = fake("", read);
        none.available = false;
        assert_eq!(steps(none, false).await.0, ["ask", "free"]);
        let mut refused = fake(stopped, read);
        refused.allow = false;
        let (log, result) = steps(refused, false).await;
        assert_eq!(log, ["sandbox", "ask"]);
        assert!(result.starts_with("permission denied"));
    }
}
