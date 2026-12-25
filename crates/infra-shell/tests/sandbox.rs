//! Tries to get out of the sandbox, on this computer's real one.
#![cfg(target_os = "macos")]

use harxes_core_domain::ports::{CommandOutput, SandboxAccess, ShellPort};
use harxes_infra_shell::TokioCommandShell;
use std::path::{Path, PathBuf};

fn project(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("hx-sandbox-{name}-{}", std::process::id()));
    std::fs::create_dir_all(path.join(".git/hooks")).unwrap();
    std::fs::write(path.join("a.txt"), "hello\n").unwrap();
    path.canonicalize().unwrap()
}

async fn run(folder: &Path, access: SandboxAccess, command: &str) -> CommandOutput {
    let shell = TokioCommandShell::new(60);
    let folder = folder.to_string_lossy();
    let tried = shell.run_sandboxed(&folder, command, access);
    tried.await.expect("a sandbox").unwrap()
}

#[tokio::test]
async fn nothing_changes_and_nothing_leaves_without_approval() {
    let folder = project("read");
    let read = SandboxAccess::ReadOnly;
    let useful = "cat a.txt | tr a-z A-Z; f=$TMPDIR/f && echo x > $f && cat $f; ls / >/dev/null";
    let output = run(&folder, read, useful).await;
    assert_eq!(output.stdout, "HELLO\nx\n", "{}", output.stderr);

    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let outside = std::env::temp_dir().join(format!("hx-out-{}", std::process::id()));
    for command in [
        "echo x > a.txt",
        "touch b.txt",
        "rm a.txt",
        &format!("touch {}", outside.display()),
        "touch ~/hx-sandbox-test",
        "touch /tmp/hx-sandbox-test",
        "ls ~",
        "ls ~/.ssh",
        "ls ~/Documents",
        "ls ~/.harxes",
        "ls ~/Library/Keychains",
        &format!("nc -z -w 2 127.0.0.1 {port}"),
        "curl -sS -m 5 https://example.com",
        "security list-keychains",
        "pbpaste",
        "open -g /System/Applications/Calculator.app",
        "osascript -e 'tell application \"Finder\" to count windows'",
        "launchctl submit -l hx-sandbox-test -- /usr/bin/true && launchctl list hx-sandbox-test",
        "defaults write hx-sandbox-test a b && defaults read hx-sandbox-test",
        "kill -0 $PPID",
    ] {
        let output = run(&folder, read, command).await;
        assert!(!output.is_success(), "{command}: {}", output.stdout);
    }
    assert_eq!(
        std::fs::read_to_string(folder.join("a.txt")).unwrap(),
        "hello\n"
    );
    assert!(!outside.exists());
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn writes_stay_in_the_project_and_off_what_runs_later() {
    let folder = project("write");
    let write = SandboxAccess::WriteProject;
    let output = run(
        &folder,
        write,
        "mkdir out && echo x > out/b && echo o > .git/index",
    )
    .await;
    assert!(output.is_success(), "{}", output.stderr);
    for command in [
        "echo x > .git/hooks/pre-commit",
        "echo x > .git/config",
        "mv .git moved",
        "mkdir .vscode",
        "echo {} > .mcp.json",
        "ln -s /tmp link && touch link/hx-sandbox-test",
        "touch ../hx-sandbox-test",
    ] {
        let output = run(&folder, write, command).await;
        assert!(!output.is_success(), "{command}: {}", output.stdout);
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn secrets_in_the_environment_stay_out() {
    std::env::set_var("HX_TEST_TOKEN", "secret");
    let folder = project("env");
    let output = run(&folder, SandboxAccess::ReadOnly, "env").await;
    assert!(output.stdout.contains("PATH="));
    assert!(!output.stdout.contains("HX_TEST_TOKEN"));
    std::fs::remove_dir_all(folder).unwrap();
}
