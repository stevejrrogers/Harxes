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
    let compile = "echo 'int main(){return 7;}' > $TMPDIR/m.c && cc $TMPDIR/m.c -o $TMPDIR/m; $TMPDIR/m; echo $?";
    let output = run(&folder, read, compile).await;
    assert_eq!(output.stdout, "7\n", "{}", output.stderr);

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

/// Allows one host, and counts the questions.
struct Only(&'static str, std::sync::atomic::AtomicUsize);

impl harxes_core_domain::ports::PermissionDecider for Only {
    fn decide_write(&self, _: &str) -> bool {
        false
    }
    fn decide_bash(&self, _: &str) -> bool {
        false
    }
    fn decide_host(&self, host: &str) -> bool {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Longer than the command itself may take.
        std::thread::sleep(std::time::Duration::from_millis(2500));
        host.starts_with(self.0)
    }
}

#[tokio::test]
async fn only_allowed_hosts_are_reached_and_asked_about_once() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            let _ = stream.read(&mut [0; 2048]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
        }
    });
    let folder = project("net");
    let decider = std::sync::Arc::new(Only("127.0.0.1:", Default::default()));
    let shell = TokioCommandShell::new(2).with_network(decider.clone());
    let place = folder.to_string_lossy();
    let run = |command: String| {
        let (shell, place) = (shell.clone(), place.to_string());
        async move {
            let tried = shell.run_sandboxed(&place, &command, SandboxAccess::ReadOnly);
            tried.await.unwrap().unwrap()
        }
    };
    let twice =
        format!("curl -sS http://127.0.0.1:{port}/a & curl -sS http://127.0.0.1:{port}/b; wait");
    let output = run(twice).await;
    assert_eq!(output.stdout, "hihi", "{}", output.stderr);
    assert_eq!(decider.1.load(std::sync::atomic::Ordering::SeqCst), 1);
    let output = run("curl -sS http://example.com".into()).await;
    assert!(output.stdout.contains("did not allow"), "{}", output.stdout);
    // Around the proxy there is no way.
    let output = run(format!("curl -sS --noproxy '*' http://127.0.0.1:{port}/")).await;
    assert!(!output.is_success());
    std::fs::remove_dir_all(folder).unwrap();
}
