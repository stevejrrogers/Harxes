//! Limits what a command can reach: no network but through our proxy, nothing of the user's home
//! beyond the project and the tools installed there, and writes only where
//! they are allowed. Uses Seatbelt on macOS and bubblewrap on Linux.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use harxes_core_domain::ports::SandboxAccess;

/// Toolchains and caches in the home folder that builds need to read. All
/// else there stays hidden: keys, documents, mail, browser data.
const READABLE_IN_HOME: [&str; 33] = [
    ".asdf",
    ".bun",
    ".cargo/bin",
    ".cargo/config.toml",
    ".cargo/env",
    ".cargo/git",
    ".cargo/registry",
    ".config/git",
    ".deno",
    ".gitconfig",
    ".gradle/caches",
    ".gradle/wrapper",
    ".local/bin",
    ".local/lib",
    ".local/share/fnm",
    ".local/share/mise",
    ".local/share/pnpm",
    ".local/share/uv",
    ".m2/repository",
    ".npm",
    ".nvm",
    ".pyenv",
    ".rbenv",
    ".rustup",
    ".sdkman",
    ".volta",
    "Library/Caches/deno",
    "Library/Caches/go-build",
    "Library/Caches/pip",
    "Library/Developer/Toolchains",
    "Library/Python",
    "Library/pnpm",
    "go",
];

/// Parts of a project that make other programs run something later, so a
/// command must not change them unseen.
const PROTECTED: [&str; 8] = [
    ".git/hooks",
    ".git/config",
    ".harxes",
    ".claude",
    ".mcp.json",
    ".vscode",
    ".idea",
    ".envrc",
];

/// Whether a command inside can reach a proxy outside. On Linux it has a
/// network of its own, with nothing in it.
pub const CAN_PROXY: bool = cfg!(target_os = "macos");

/// A folder for temporary files that goes away with the command.
pub struct Scratch(PathBuf);

impl Scratch {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("harxes-run-{}-{number}", std::process::id());
        let path = std::env::temp_dir().canonicalize()?.join(name);
        let mut folder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        // Fails when it is there already, so nobody can have prepared it.
        folder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The command to start instead of a plain shell. None when this computer has
/// no sandbox, or the project is not something that can be told apart from
/// the rest of the home folder.
pub fn command(
    folder: &str,
    access: SandboxAccess,
    proxy: Option<u16>,
) -> Option<(tokio::process::Command, Scratch)> {
    let folder = Path::new(folder).canonicalize().ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?)
        .canonicalize()
        .ok()?;
    if home.starts_with(&folder) {
        return None;
    }
    let scratch = Scratch::new().ok()?;
    let mut command = platform(&folder, &home, &scratch.0, access, proxy)?;
    for (name, _) in std::env::vars_os() {
        if is_secret(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
    command.env("TMPDIR", &scratch.0);
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
        command.env_remove(name).env_remove(name.to_lowercase());
        if let (Some(port), true) = (proxy, name != "NO_PROXY") {
            let address = format!("http://127.0.0.1:{port}");
            command
                .env(name, &address)
                .env(name.to_lowercase(), address);
        }
    }
    // Node asks for the proxy only when told to.
    command.env("NODE_USE_ENV_PROXY", "1");
    Some((command, scratch))
}

fn is_secret(name: &str) -> bool {
    let name = name.to_uppercase();
    let words = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];
    words.iter().any(|word| name.contains(word))
        || name.ends_with("KEY")
        || name.ends_with("KEY_ID")
        || name.ends_with("_AUTH")
        || name == "SSH_AUTH_SOCK"
        || name == "DATABASE_URL"
}

/// What the home folder lets a command read, including where a linked
/// worktree keeps its history.
fn readable(folder: &Path, home: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = READABLE_IN_HOME.iter().map(|p| home.join(p)).collect();
    let link = std::fs::read_to_string(folder.join(".git")).unwrap_or_default();
    if let Some(git) = link.trim().strip_prefix("gitdir: ") {
        // .../.git/worktrees/name
        let git = folder.join(git);
        let main = git.ancestors().find(|path| path.ends_with(".git"));
        paths.extend(main.map(Path::to_path_buf));
    }
    paths
}

#[cfg(target_os = "macos")]
fn platform(
    folder: &Path,
    home: &Path,
    scratch: &Path,
    access: SandboxAccess,
    proxy: Option<u16>,
) -> Option<tokio::process::Command> {
    // Everything not named is refused, such as the keychain, the clipboard,
    // and asking another program to do the work.
    let mut rules = String::from(
        r#"(version 1)
(deny default)
(allow process-exec process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow sysctl-read)
(allow ipc-posix-sem)
(allow mach-lookup
  (global-name "com.apple.system.opendirectoryd.libinfo")
  (global-name "com.apple.system.opendirectoryd.membership")
  (global-name "com.apple.system.logger")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.bsd.dirhelper"))
(allow file-read*)
(deny file-read* (subpath (param "HOME")) (subpath "/Volumes"))
(allow file-read-metadata (subpath (param "HOME")))
(allow file-read* (subpath (param "FOLDER")) (subpath (param "SCRATCH")))
(allow file-ioctl (literal "/dev/dtracehelper"))
(allow file-write* (subpath (param "SCRATCH")) (literal "/dev/null")
  (literal "/dev/zero") (literal "/dev/dtracehelper"))
"#,
    );
    let mut paths = vec![
        ("HOME".to_string(), home.to_path_buf()),
        ("FOLDER".to_string(), folder.to_path_buf()),
        ("SCRATCH".to_string(), scratch.to_path_buf()),
    ];
    // Paths are passed apart from the rules, so none can change them.
    for (index, path) in readable(folder, home).into_iter().enumerate() {
        rules.push_str(&format!(
            "(allow file-read* (subpath (param \"R{index}\")))\n"
        ));
        paths.push((format!("R{index}"), path));
    }
    if let Some(port) = proxy {
        let rule = format!("(allow network-outbound (remote tcp \"localhost:{port}\"))\n");
        rules.push_str(&rule);
    }
    if access == SandboxAccess::WriteProject {
        rules.push_str("(allow file-write* (subpath (param \"FOLDER\")))\n");
        for (index, name) in PROTECTED.iter().enumerate() {
            rules.push_str(&format!(
                "(deny file-write* (subpath (param \"P{index}\")))\n"
            ));
            paths.push((format!("P{index}"), folder.join(name)));
        }
        // Or the folder could be moved away and put back changed.
        rules.push_str("(deny file-write-unlink (literal (param \"GIT\")))\n");
        paths.push(("GIT".into(), folder.join(".git")));
    }
    let mut command = tokio::process::Command::new("/usr/bin/sandbox-exec");
    command.arg("-p").arg(rules);
    for (name, path) in paths {
        let mut value = std::ffi::OsString::from(format!("{name}="));
        value.push(path);
        command.arg("-D").arg(value);
    }
    command.args(["/bin/sh", "-c"]);
    Some(command)
}

#[cfg(target_os = "linux")]
fn platform(
    folder: &Path,
    home: &Path,
    scratch: &Path,
    access: SandboxAccess,
    _proxy: Option<u16>,
) -> Option<tokio::process::Command> {
    let program = ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .find(|path| Path::new(path).exists())?;
    let mut command = tokio::process::Command::new(program);
    command.args(["--unshare-all", "--die-with-parent", "--new-session"]);
    command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    // Sockets of other programs live in these, Docker's for one.
    command.args(["--tmpfs", "/run", "--tmpfs", "/tmp", "--tmpfs"]);
    command.arg(home);
    let mut bind = |how: &str, path: &Path| {
        command.arg(how).arg(path).arg(path);
    };
    for path in readable(folder, home) {
        bind("--ro-bind-try", &path);
    }
    if access == SandboxAccess::WriteProject {
        bind("--bind", folder);
        for name in PROTECTED {
            bind("--ro-bind-try", &folder.join(name));
        }
    } else {
        bind("--ro-bind", folder);
    }
    bind("--bind", scratch);
    command.arg("--chdir").arg(folder);
    command.args(["--", "/bin/sh", "-c"]);
    Some(command)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(
    _: &Path,
    _: &Path,
    _: &Path,
    _: SandboxAccess,
    _: Option<u16>,
) -> Option<tokio::process::Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_known_by_their_names() {
        for name in [
            "GITHUB_TOKEN",
            "OPENAI_API_KEY",
            "AWS_ACCESS_KEY_ID",
            "db_password",
        ] {
            assert!(is_secret(name), "{name}");
        }
        for name in ["PATH", "HOME", "LANG", "CARGO_HOME", "KEYBOARD"] {
            assert!(!is_secret(name), "{name}");
        }
    }
}
