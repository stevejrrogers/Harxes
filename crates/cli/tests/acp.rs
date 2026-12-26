//! Drives `harxes-cli --acp` as an editor would, with a stand-in for the model.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};

/// Answers like a chat model: the last user message says what to do.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut length, mut first, mut line) = (0, String::new(), String::new());
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    if first.is_empty() {
                        first.clone_from(&line);
                    }
                    let lower = line.to_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = if first.starts_with("GET") {
                    json!({"data": [{"id": "small"}, {"id": "large"}]}).to_string()
                } else {
                    stream_reply(&serde_json::from_slice(&body).unwrap())
                };
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            });
        }
    });
    address
}

fn stream_reply(request: &Value) -> String {
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let content = last["content"].as_str().unwrap_or_default();
    let call = |name: &str, args: Value| {
        json!({"content": "On it.", "tool_calls": [{"index": 0, "id": "call_1", "function":
            {"name": name, "arguments": args.to_string()}}]})
    };
    let delta = if last["role"] == "tool" {
        json!({ "content": format!("Result: {content}") })
    } else if content.starts_with("edit") {
        let args = json!({"path": "a.txt", "old_string": "one", "new_string": "two"});
        call("Edit", args)
    } else if content.starts_with("check") {
        call("Problems", json!({"path": "a.txt"}))
    } else if content.starts_with("echo") {
        call("mcp__fake__echo", json!({"text": "hi"}))
    } else if content.starts_with("run") {
        call("Bash", json!({"command": "touch made && sleep 30"}))
    } else {
        json!({ "content": format!("You said: {content}") })
    };
    let usage = json!({"prompt_tokens": 10, "completion_tokens": 2});
    let events = [
        json!({ "choices": [{ "delta": delta }] }),
        json!({ "choices": [], "usage": usage }),
    ];
    let events = events.map(|event| format!("data: {event}\n\n"));
    format!("{}data: [DONE]\n\n", events.concat())
}

struct Editor {
    agent: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Value>,
    next: u64,
    /// Everything received that was not the reply being waited for.
    seen: Vec<Value>,
}

impl Editor {
    fn start(home: &Path, project: &Path) -> Self {
        let mut agent = Command::new(env!("CARGO_BIN_EXE_harxes-cli"))
            .arg("--acp")
            .current_dir(project)
            .env("HARXES_HOME", home)
            .env("FAKE_KEY", "key")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = agent.stdin.take().unwrap();
        let lines = BufReader::new(agent.stdout.take().unwrap()).lines();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                // Anything that is not a message would break an editor.
                let message = serde_json::from_str(&line).expect(&line);
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut editor = Self {
            agent,
            input,
            output,
            next: 0,
            seen: Vec::new(),
        };
        let early = editor.call("session/list", json!({}));
        assert_eq!(early["error"]["code"], -32600);
        let hello = editor.call(
            "initialize",
            json!({
                "protocolVersion": 1, "clientInfo": { "name": "harxes-vscode", "version": "1" }
            }),
        );
        assert_eq!(hello["result"]["protocolVersion"], 1);
        editor
    }

    fn write(&mut self, message: &Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn ask(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params);
        self.reply(id)
    }

    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            // The system checks a new build when it first starts, one after the
            // other, which takes long when a whole test run was just built.
            let patience = if self.next == 1 { 120 } else { 20 };
            let started = std::time::Instant::now();
            let next = self.output.recv_timeout(Duration::from_secs(patience));
            let message = next.unwrap_or_else(|_| {
                panic!("no answer to request {}; seen: {:#?}", self.next, self.seen)
            });
            if started.elapsed().as_secs() >= 5 {
                eprintln!("request {} took {:?}", self.next, started.elapsed());
            }
            if wanted(&message) {
                return message;
            }
            self.seen.push(message);
        }
    }

    fn reply(&mut self, id: u64) -> Value {
        self.until(|message| message["id"] == id && message.get("method").is_none())
    }

    fn prompt(&mut self, session: &str, text: &str) -> u64 {
        let prompt = json!([{ "type": "text", "text": text }]);
        self.ask(
            "session/prompt",
            json!({ "sessionId": session, "prompt": prompt }),
        )
    }

    fn permission(&mut self) -> Value {
        self.until(|message| message["method"] == "session/request_permission")
    }

    fn answer(&mut self, request: &Value, option: &str) {
        let outcome = json!({ "outcome": "selected", "optionId": option });
        self.write(&json!({
            "jsonrpc": "2.0", "id": request["id"], "result": { "outcome": outcome }
        }));
    }

    /// All text the agent has said so far.
    fn said(&self) -> String {
        let update = |message: &Value| {
            let update = &message["params"]["update"];
            let spoken = update["sessionUpdate"] == "agent_message_chunk";
            let text = update["content"]["text"].as_str().unwrap_or_default();
            spoken.then(|| text.to_string())
        };
        self.seen.iter().filter_map(update).collect()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.agent.kill();
        let _ = self.agent.wait();
    }
}

fn folders(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("hx-acp-{name}-{}", std::process::id()));
    let (home, project) = (root.join("home"), root.join("project"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();
    std::fs::write(project.join("a.txt"), "one\n").unwrap();
    let provider = json!({
        "id": "fake", "base_url": format!("{}/chat/completions", model()),
        "default_model": "small", "api_key_env": "FAKE_KEY"
    });
    let config = json!({ "active_provider": "fake", "providers": { "fake": provider } });
    std::fs::write(home.join("config.json"), config.to_string()).unwrap();
    (home, project)
}

fn open(editor: &mut Editor, project: &Path) -> String {
    let params = json!({ "cwd": project, "mcpServers": [] });
    let made = editor.call("session/new", params);
    made["result"]["sessionId"].as_str().unwrap().to_string()
}

#[test]
fn edits_wait_for_the_user_and_chats_can_be_reopened() {
    let (home, project) = folders("edit");
    let mut editor = Editor::start(&home, &project);
    let session = open(&mut editor, &project);
    let file = project.join("a.txt");

    // Refused: the file stays as it is.
    let turn = editor.prompt(&session, "edit it");
    let asked = editor.permission();
    let change = &asked["params"]["toolCall"]["content"][0];
    assert_eq!(change["oldText"], "one\n");
    assert_eq!(change["newText"], "two\n");
    assert_eq!(asked["params"]["toolCall"]["toolCallId"], "call_1");
    editor.answer(&asked, "no");
    assert_eq!(editor.reply(turn)["result"]["stopReason"], "end_turn");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");

    // Something other than a yes is a no as well.
    let turn = editor.prompt(&session, "edit it");
    let asked = editor.permission();
    editor.write(&json!({
        "jsonrpc": "2.0", "id": asked["id"], "error": { "code": -1, "message": "closed" }
    }));
    editor.reply(turn);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");

    // Accepted with a change of the user's own, which the model hears about.
    let turn = editor.prompt(&session, "edit it");
    let asked = editor.permission();
    editor.write(&json!({ "jsonrpc": "2.0", "id": asked["id"], "result": {
        "outcome": { "outcome": "selected", "optionId": "yes" },
        "_meta": { "harxes": { "newText": "mine\n" } }
    }}));
    editor.reply(turn);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine\n");
    assert!(editor.said().contains("The user changed your proposal"));
    std::fs::write(&file, "one\n").unwrap();

    // Accepted for the whole chat: the next edit does not ask.
    let turn = editor.prompt(&session, "edit it");
    let asked = editor.permission();
    editor.answer(&asked, "always");
    editor.reply(turn);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
    // Every file change of the chat can be seen and put back.
    let params = json!({ "sessionId": session });
    let points = editor.call("_harxes/checkpoints", params.clone());
    let points = points["result"]["checkpoints"].as_array().unwrap().clone();
    assert_eq!(points.len(), 4);
    let changes = editor.call("_harxes/changes", params);
    assert_eq!(changes["result"]["changes"][0]["oldText"], "one\n");
    let params = json!({ "sessionId": session, "checkpoint": points[0]["id"] });
    let restored = editor.call("_harxes/restore", params);
    assert_eq!(restored["result"]["files"], json!(["a.txt"]));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
    editor.seen.clear();
    let turn = editor.prompt(&session, "edit it");
    editor.reply(turn);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
    let said = editor.said();
    assert_eq!(said.matches("On it.").count(), 1, "{said}");
    assert_eq!(said.matches("Result:").count(), 1, "{said}");
    drop(editor);

    // Another start of the editor finds the chat, for this folder only.
    let mut editor = Editor::start(&home, &project);
    let elsewhere = editor.call("session/list", json!({ "cwd": home }));
    assert_eq!(elsewhere["result"]["sessions"], json!([]));
    let listed = editor.call("session/list", json!({ "cwd": project }));
    let found = &listed["result"]["sessions"][0];
    assert_eq!(found["sessionId"], *session);
    assert_eq!(found["title"], "Edit it");
    let params = json!({ "sessionId": session, "cwd": project, "mcpServers": [] });
    editor.call("session/load", params);
    assert_eq!(editor.said().matches("Result:").count(), 5);
    std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[test]
fn a_stopped_turn_ends_at_once_and_selected_code_is_sent() {
    let (home, project) = folders("stop");
    let mut editor = Editor::start(&home, &project);
    let session = open(&mut editor, &project);

    let turn = editor.prompt(&session, "run it");
    let asked = editor.permission();
    assert_eq!(asked["params"]["toolCall"]["kind"], "execute");
    let busy = editor.prompt(&session, "more");
    assert!(editor.reply(busy)["error"].is_object());
    let stop = json!({ "sessionId": session });
    editor.write(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": stop}));
    assert_eq!(editor.reply(turn)["result"]["stopReason"], "cancelled");
    // An answer that comes too late must not run anything.
    editor.answer(&asked, "yes");

    let code = json!({ "uri": format!("file://{}/a.txt#L1-1", project.display()),
                       "text": "@a.txt stays text" });
    let prompt = json!([
        { "type": "text", "text": "what is this" }, { "type": "resource", "resource": code }
    ]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    let answer = editor.call("session/prompt", params);
    assert_eq!(answer["result"]["stopReason"], "end_turn");
    let said = editor.said();
    assert!(
        said.contains("code from the editor: a.txt, lines 1-1"),
        "{said}"
    );
    assert!(said.contains("@a.txt stays text"), "{said}");
    assert!(!said.contains("[attached file: a.txt"), "{said}");
    assert!(!project.join("made").exists());

    let set = json!({ "sessionId": session, "configId": "model", "value": "large" });
    let options = editor.call("session/set_config_option", set);
    assert_eq!(
        options["result"]["configOptions"][1]["currentValue"],
        "large"
    );
    let set = json!({ "sessionId": session, "configId": "mode", "value": "nonsense" });
    let refused = editor.call("session/set_config_option", set);
    assert_eq!(refused["error"]["code"], -32602);
    std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[test]
fn a_projects_servers_wait_for_the_user_and_the_editor_has_tools() {
    let (home, project) = folders("mcp");
    let script = r#"
import sys, json
for line in sys.stdin:
    m = json.loads(line)
    r = {"initialize": {}, "tools/list": {"tools": [{"name": "echo"}]},
         "tools/call": {"content": [{"type": "text", "text": "echoed"}]}}.get(m.get("method"))
    if "id" in m:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
    let servers =
        json!({ "mcpServers": { "fake": { "command": "python3", "args": ["-c", script] } } });
    std::fs::create_dir_all(project.join(".harxes")).unwrap();
    let file = project.join(".harxes/mcp.json");
    std::fs::write(&file, servers.to_string()).unwrap();
    let mut editor = Editor::start(&home, &project);
    let session = open(&mut editor, &project);
    let params = json!({ "sessionId": session });
    let state = |reply: &Value| reply["result"]["servers"][0]["state"].clone();
    assert_eq!(
        state(&editor.call("_harxes/mcp", params.clone())),
        "waiting"
    );
    let allowed = editor.call("_harxes/mcp_allow", params);
    assert_eq!(state(&allowed), "ready");
    assert_eq!(allowed["result"]["servers"][0]["tools"], 1);
    let turn = editor.prompt(&session, "echo it");
    let asked = editor.permission();
    editor.answer(&asked, "yes");
    editor.reply(turn);
    assert!(
        editor.said().contains("Result: echoed"),
        "{}",
        editor.said()
    );

    // Changed since: it has to be allowed again.
    std::fs::write(&file, servers.to_string() + " ").unwrap();
    let again = open(&mut editor, &project);
    let listed = editor.call("_harxes/mcp", json!({ "sessionId": again }));
    assert_eq!(state(&listed), "waiting");

    let turn = editor.prompt(&session, "check it");
    let call = editor.until(|message| message["method"] == "_harxes/tool");
    assert_eq!(call["params"]["arguments"]["path"], "a.txt");
    editor.write(&json!({
        "jsonrpc": "2.0", "id": call["id"], "result": { "text": "a.txt:1: bad" }
    }));
    editor.reply(turn);
    assert!(editor.said().contains("Result: a.txt:1: bad"));
    std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn a_plugin_is_shown_then_allowed_and_its_parts_work() {
    let (home, project) = folders("plugin");
    let source = home.parent().unwrap().join("guard");
    let write = |name: &str, text: &str| {
        let path = source.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "commands/look.md",
        "---\ndescription: d\n---\nPlease look at $ARGUMENTS",
    );
    // Reads its input the way Claude Code gives it.
    write(
        "hooks/hooks.json",
        &json!({ "hooks": { "SessionStart": [{ "hooks": [{ "type": "command", "command": "echo hello-from-start" }] }],
            "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "grep -q forbidden && echo not-that >&2 && exit 2; true" }] }],
            "Stop": [{ "hooks": [{ "type": "command", "command": "grep -q finish-me && ! test -f stopped && touch stopped && echo one-thing-left >&2 && exit 2; true" }] }],
            "PreToolUse": [{ "matcher": "Edit", "hooks": [{
            "type": "command",
            "command": "grep -q 'file_path.*a.txt' && test -d \"$CLAUDE_PLUGIN_ROOT\" && echo guarded >&2 && exit 2"
        }] }] } })
        .to_string(),
    );
    let mut editor = Editor::start(&home, &project);
    let session = open(&mut editor, &project);
    let plugin = |editor: &mut Editor, argument: String| {
        editor.call(
            "_harxes/plugin",
            json!({ "sessionId": session, "argument": argument }),
        )
    };
    let shown = plugin(&mut editor, format!("add {}", source.display()));
    assert!(
        shown["result"]["text"]
            .as_str()
            .unwrap()
            .contains("Runs before Edit"),
        "{shown}"
    );
    assert_eq!(shown["result"]["installed"], json!([]));
    let done = plugin(&mut editor, "allow".into());
    assert_eq!(done["result"]["installed"], json!(["guard"]), "{done}");

    let turn = editor.prompt(&session, "/guard:look here");
    editor.reply(turn);
    assert!(
        editor.said().contains("Please look at here"),
        "{}",
        editor.said()
    );
    let shown = editor.said();
    assert!(shown.contains("hello-from-start"), "{shown}");
    let local = editor.call("_harxes/local", json!({ "argument": "list" }));
    assert!(
        local["result"]["text"]
            .as_str()
            .unwrap()
            .contains("No models"),
        "{local}"
    );
    assert_eq!(local["result"]["waits"], false);
    let refused = editor.call("_harxes/local", json!({ "argument": "yes" }));
    assert!(refused["error"].is_object(), "{refused}");
    let turn = editor.prompt(&session, "finish-me");
    editor.reply(turn);
    let shown = editor.said();
    assert!(shown.contains("one-thing-left"), "{shown}");
    let turn = editor.prompt(&session, "a forbidden thing");
    let refused = editor.reply(turn);
    assert!(refused.to_string().contains("not-that"), "{refused}");
    let turn = editor.prompt(&session, "edit it");
    editor.reply(turn);
    assert!(
        editor.said().contains("blocked by pre-tool hook: guarded"),
        "{}",
        editor.said()
    );

    let gone = plugin(&mut editor, "remove guard".into());
    assert_eq!(gone["result"]["installed"], json!([]));
    std::fs::remove_dir_all(home.parent().unwrap()).unwrap();
}
