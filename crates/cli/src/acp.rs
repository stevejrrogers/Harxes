//! Serves editors over stdin and stdout with the Agent Client Protocol
//! (agentclientprotocol.com), version 1. Methods starting with `_harxes/` are
//! our own additions, for signing in from the VS Code extension.

mod editor;
mod updates;

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use base64::Engine as _;
use harxes_core_domain::ports::{ConfigStorePort, HarxesConfig, SessionStorePort, EFFORT_LEVELS};
use harxes_infra_auth::{oauth, EnvSecretsVault};
use harxes_infra_fs::checkpoints::Checkpoints;
use harxes_infra_mcp::McpServerConfig;
use harxes_infra_session::{JsonConfigStore, JsonSessionStore};
use serde_json::{json, Value};

use crate::chat::{Chat, Env, TurnEvent, TurnOutcome};
use crate::compose::{self, PermissionMode, RequestKind};
use crate::copilot::{self, LoginUpdate};
use crate::mcp::{self, Scope};
use crate::{steps, workflow};
use updates::Sent;

const INVALID_REQUEST: i64 = -32600;
const NO_METHOD: i64 = -32601;
const BAD_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const SIGN_IN_FIRST: i64 = -32000;
const NOT_FOUND: i64 = -32002;

/// Why a request failed: a JSON-RPC code and a message for the user.
type Refusal = (i64, String);

const MODES: [(&str, PermissionMode); 4] = [
    ("ask", PermissionMode::Ask),
    ("accept-edits", PermissionMode::AcceptEdits),
    ("plan", PermissionMode::Plan),
    ("auto", PermissionMode::Auto),
];

/// Work done outside the main loop.
enum Background {
    Models(String, String, Result<Vec<(String, String)>, String>),
    LoginCode {
        code: String,
        url: String,
    },
    LoginPage(String),
    LoginDone(Result<String, String>),
    /// The request to answer, and what came of it.
    Local(Value, Result<crate::local::Done, String>),
    LocalProgress(u64),
}

/// An approval the editor is showing.
struct Asked {
    /// Id of our request to the editor, and of the one in the gate.
    request: u64,
    gate: u64,
    kind: RequestKind,
    word: Option<String>,
    call: String,
    /// The step was made up for this question, so nothing else will end it.
    alone: bool,
}

struct Session {
    chat: Chat,
    /// Id of the `session/prompt` request being worked on.
    prompt: Option<Value>,
    sent: Sent,
    asked: Option<Asked>,
    models: Vec<(String, String)>,
    /// Why there is no agent.
    refused: Option<String>,
    noted: Option<String>,
}

struct Login {
    request: Value,
    task: tokio::task::AbortHandle,
}

struct Server {
    runtime: tokio::runtime::Runtime,
    store: JsonSessionStore,
    config: JsonConfigStore,
    sessions: BTreeMap<String, Session>,
    events: (mpsc::Sender<TurnEvent>, mpsc::Receiver<TurnEvent>),
    background: (mpsc::Sender<Background>, mpsc::Receiver<Background>),
    /// Tool calls the editor is working on.
    editor: editor::Waiting,
    initialized: bool,
    /// The client is our extension and knows the `_harxes/` messages.
    ours: bool,
    notices: bool,
    login: Option<Login>,
}

pub fn serve() -> Result<(), String> {
    // Stdout belongs to the protocol.
    crate::ui::tui_mode(true);
    let (lines, incoming) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut server = Server::new()?;
    loop {
        let busy = server.sessions.values().any(|s| s.chat.busy());
        let wait = Duration::from_millis(if busy { 25 } else { 100 });
        match incoming.recv_timeout(wait) {
            Ok(line) => server.receive(&line),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        server.poll();
    }
    // The editor is gone: keep what was done.
    for session in server.sessions.values_mut() {
        let _ = session.chat.stop(&server.store);
    }
    Ok(())
}

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{message}")
        .and_then(|()| out.flush())
        .is_err()
    {
        std::process::exit(0);
    }
}

fn notify(method: &str, params: Value) {
    send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
}

fn update(session: &str, update: Value) {
    let params = json!({ "sessionId": session, "update": update });
    notify("session/update", params);
}

fn respond(id: &Value, result: Result<Value, Refusal>) {
    let mut message = json!({ "jsonrpc": "2.0", "id": id });
    match result {
        Ok(result) => message["result"] = result,
        Err((code, text)) => message["error"] = json!({ "code": code, "message": text }),
    }
    send(&message);
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, Refusal> {
    let value = params[key].as_str();
    value.ok_or_else(|| (BAD_PARAMS, format!("{key} is missing")))
}

impl Server {
    fn new() -> Result<Self, String> {
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|error| format!("could not start the runtime: {error}"))?;
        let home = compose::default_config_dir();
        Ok(Self {
            runtime,
            store: JsonSessionStore::new(&home),
            config: JsonConfigStore::new(&home),
            sessions: BTreeMap::new(),
            events: mpsc::channel(),
            background: mpsc::channel(),
            editor: Default::default(),
            initialized: false,
            ours: false,
            notices: false,
            login: None,
        })
    }

    fn next_id(&self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    // ---- Messages from the editor ----

    fn receive(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return respond(&Value::Null, Err((-32700, "not valid JSON".into())));
        };
        let Some(method) = message["method"].as_str() else {
            return self.answered(&message);
        };
        let params = &message["params"];
        let Some(id) = message.get("id") else {
            match method {
                "session/cancel" => self.cancel(params["sessionId"].as_str().unwrap_or_default()),
                "_harxes/login_cancel" => self.cancel_login(),
                _ => {}
            }
            return;
        };
        if !self.initialized && method != "initialize" {
            let text = "initialize comes first".to_string();
            return respond(id, Err((INVALID_REQUEST, text)));
        }
        match method {
            // Answered later, when the work is done.
            "session/prompt" => {
                if let Err(refusal) = self.prompt(id, params) {
                    respond(id, Err(refusal));
                }
            }
            "_harxes/local" => {
                let argument = params["argument"].as_str().unwrap_or_default().to_string();
                let (id, results) = (id.clone(), self.background.0.clone());
                self.runtime.spawn(async move {
                    let tell = |percent| {
                        let _ = results.send(Background::LocalProgress(percent));
                    };
                    let done = crate::local::command(&argument, tell).await;
                    let _ = results.send(Background::Local(id, done));
                });
            }
            "authenticate" | "_harxes/login" => {
                if let Err(refusal) = self.start_login(id, params) {
                    respond(id, Err(refusal));
                }
            }
            // These are followed by news about the session.
            "session/new" => {
                let made = self.new_session(params);
                let session = made.as_ref().ok().cloned();
                let result = made.map(|session| {
                    let mut reply = self.options(&session);
                    reply["sessionId"] = session.into();
                    reply
                });
                respond(id, result);
                self.introduce(session.as_deref());
            }
            "session/load" | "session/resume" => {
                let opened = self.open_session(params);
                let session = opened.as_ref().ok().cloned();
                if let (Some(session), "session/load") = (&session, method) {
                    self.replay(session);
                }
                respond(id, opened.map(|session| self.options(&session)));
                self.introduce(session.as_deref());
            }
            _ => {
                let result = self.request(method, params);
                respond(id, result);
            }
        }
    }

    fn request(&mut self, method: &str, params: &Value) -> Result<Value, Refusal> {
        match method {
            "initialize" => Ok(self.initialize(params)),
            "session/list" => Ok(self.list(params["cwd"].as_str())),
            "session/close" => {
                let id = text(params, "sessionId")?;
                self.cancel(id);
                self.sessions.remove(id);
                Ok(json!({}))
            }
            "session/delete" => {
                let id = text(params, "sessionId")?;
                self.cancel(id);
                let folder = self.store.load(id).and_then(|record| record.workspace);
                self.sessions.remove(id);
                let home = compose::default_config_dir();
                if let Some(points) = folder.and_then(|f| Checkpoints::open(&home, Path::new(&f))) {
                    points.forget(id);
                }
                let deleted = self.store.delete(id);
                deleted.map_err(|error| (NOT_FOUND, format!("Could not delete it: {error}")))?;
                Ok(json!({}))
            }
            "session/set_mode" => {
                let mode = text(params, "modeId")?;
                self.set_option(text(params, "sessionId")?, "mode", mode)?;
                Ok(json!({}))
            }
            "session/set_config_option" => {
                let id = text(params, "sessionId")?;
                self.set_option(id, text(params, "configId")?, text(params, "value")?)?;
                Ok(json!({ "configOptions": self.options(id)["configOptions"] }))
            }
            "_harxes/save_key" => self.save_key(params),
            "_harxes/checkpoints" => {
                let id = text(params, "sessionId")?;
                let points = self.session(id)?.chat.checkpoints();
                Ok(json!({ "checkpoints": points.map_or(Vec::new(), |points| points.list(id)) }))
            }
            "_harxes/changes" => self.changes(params),
            "_harxes/plugin" => {
                let id = text(params, "sessionId")?.to_string();
                let chat = &mut self.session(&id)?.chat;
                let argument = text(params, "argument")?;
                let changes = argument.starts_with("allow") || argument.starts_with("remove");
                if chat.busy() && changes {
                    return Err((BAD_PARAMS, "Wait for the reply to end first".into()));
                }
                let said = chat.plugin_command(argument);
                let said = said.map_err(|error| (BAD_PARAMS, error))?;
                self.introduce(Some(&id));
                let home = compose::default_config_dir();
                let installed = harxes_infra_fs::plugins::installed(Path::new(&home));
                let names: Vec<_> = installed.into_iter().map(|one| one.name).collect();
                Ok(json!({ "text": said, "installed": names }))
            }
            "_harxes/mcp" => self.mcp(params),
            "_harxes/mcp_allow" => {
                let project = self.project(params)?;
                mcp::trust(&project).map_err(|error| (INTERNAL, error))?;
                self.reconnect(params)
            }
            "_harxes/mcp_save" => {
                let project = self.project(params)?;
                let scope = match text(params, "scope")? {
                    "project" => Scope::Project,
                    "user" => Scope::User,
                    other => return Err((BAD_PARAMS, format!("no scope {other}"))),
                };
                let server = Some(&params["server"]).filter(|server| !server.is_null());
                let server = server.map(|server| serde_json::from_value(server.clone()));
                let server = server
                    .transpose()
                    .map_err(|e| (BAD_PARAMS, e.to_string()))?;
                mcp::save(scope, Some(&project), text(params, "name")?, server)
                    .map_err(|error| (BAD_PARAMS, error))?;
                self.reconnect(params)
            }
            "_harxes/restore" => self.restore(params),
            _ => Err((NO_METHOD, format!("unknown method {method}"))),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.initialized = true;
        self.ours = params["clientInfo"]["name"] == "harxes-vscode";
        self.notices = params["clientCapabilities"]["session"]["notices"].is_object();
        json!({
            "protocolVersion": 1,
            "agentInfo": {
                "name": "harxes", "title": "Harxes", "version": env!("CARGO_PKG_VERSION")
            },
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true, "embeddedContext": true },
                "mcpCapabilities": { "http": true },
                "sessionCapabilities": { "list": {}, "delete": {}, "resume": {}, "close": {} },
            },
            "authMethods": [
                { "id": "chatgpt", "name": "Continue with ChatGPT",
                  "description": "Uses your ChatGPT plan, on plans that allow it" },
                { "id": "openrouter", "name": "Sign in with OpenRouter" },
            ],
        })
    }

    // ---- Sessions ----

    fn session(&mut self, id: &str) -> Result<&mut Session, Refusal> {
        let session = self.sessions.get_mut(id);
        session.ok_or_else(|| (NOT_FOUND, "This chat is not open".into()))
    }

    fn workspace(params: &Value) -> Result<PathBuf, Refusal> {
        let path = PathBuf::from(text(params, "cwd")?);
        if !path.is_absolute() || !path.is_dir() {
            return Err((BAD_PARAMS, "cwd must be the full path of a folder".into()));
        }
        Ok(path)
    }

    fn new_session(&mut self, params: &Value) -> Result<String, Refusal> {
        let config = self.config.load();
        let mut chat = Chat::new();
        chat.workspace = Some(Self::workspace(params)?);
        chat.coding = true;
        chat.provider_id = compose::default_provider_id();
        if config.active_provider.as_deref() == Some(chat.provider_id.as_str()) {
            chat.model = config.active_model.unwrap_or_default();
        }
        chat.extras.servers = editor_servers(&params["mcpServers"]);
        if self.ours {
            // The chat may take the id of a saved one later; the editor needs
            // none, since it answers for the whole window.
            let tools = editor::EditorTools::new(self.editor.clone());
            chat.extras.backends = vec![Arc::new(tools)];
        }
        let id = chat.id.clone();
        let session = Session {
            chat,
            prompt: None,
            sent: Sent::default(),
            asked: None,
            models: Vec::new(),
            refused: None,
            noted: None,
        };
        self.sessions.insert(id.clone(), session);
        self.connect(&id);
        Ok(id)
    }

    fn open_session(&mut self, params: &Value) -> Result<String, Refusal> {
        let id = text(params, "sessionId")?.to_string();
        if self.sessions.contains_key(&id) {
            // Another window of the same editor may have reloaded.
            self.cancel(&id);
        }
        let record = self.store.load(&id);
        let record = record.ok_or_else(|| (NOT_FOUND, "This chat no longer exists".into()))?;
        let made = self.new_session(params)?;
        if let Some(mut session) = self.sessions.remove(&made) {
            session.chat.load(id.clone(), Some(record));
            self.sessions.insert(id.clone(), session);
        }
        self.load_models(&id);
        Ok(id)
    }

    /// Send the whole conversation, for an editor that shows it again.
    fn replay(&mut self, id: &str) {
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        for news in updates::replay(&session.chat.transcript, session.chat.project()) {
            update(id, news);
        }
    }

    fn connect(&mut self, id: &str) {
        if let Some(session) = self.sessions.get_mut(id) {
            session.refused = session.chat.connect().err();
        }
        self.load_models(id);
    }

    fn load_models(&mut self, id: &str) {
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        let Some(engine) = &session.chat.engine else {
            return;
        };
        let (agent, results) = (engine.agent.clone(), self.background.0.clone());
        let (id, provider) = (id.to_string(), session.chat.provider_id.clone());
        self.runtime.spawn(async move {
            let models = agent.models().await;
            let _ = results.send(Background::Models(id, provider, models));
        });
    }

    /// Tell the editor what it cannot know from the reply to its request.
    fn introduce(&mut self, id: Option<&str>) {
        let Some((id, session)) = id.and_then(|id| Some((id, self.sessions.get(id)?))) else {
            return;
        };
        let home = compose::default_config_dir();
        let commands = workflow::custom_commands(session.chat.project(), Path::new(&home));
        let mut known = vec![json!({
            "name": "compact", "description": "Summarize this chat to free up context"
        })];
        known.extend(commands.iter().map(|(name, body)| {
            let about = body.lines().find(|line| !line.trim().is_empty());
            let about: String = about.unwrap_or_default().chars().take(80).collect();
            let mut command = json!({ "name": name, "description": about });
            if body.contains("$ARGUMENTS") {
                command["input"] = json!({ "hint": "arguments" });
            }
            command
        }));
        let news = json!({
            "sessionUpdate": "available_commands_update", "availableCommands": known
        });
        update(id, news);
        if let Some(reason) = &session.refused {
            self.notice(id, "warning", reason);
        }
        if session.chat.waiting_servers() {
            if self.ours {
                notify("_harxes/mcp_waiting", json!({ "sessionId": id }));
            } else {
                let how = "This project wants to start MCP servers. Allow them with /mcp allow in the Harxes terminal app.";
                self.notice(id, "warning", how);
            }
        }
    }

    fn notice(&self, id: &str, severity: &str, title: &str) {
        if self.notices {
            let news = json!({ "sessionUpdate": "notice", "severity": severity, "title": title });
            update(id, news);
        }
    }

    fn list(&self, cwd: Option<&str>) -> Value {
        const MOST: usize = 100;
        let ids = self.store.list();
        let found = ids.iter().filter_map(|id| {
            let record = self.store.load(id)?;
            let folder = record.workspace.clone()?;
            if cwd.is_some_and(|cwd| cwd != folder) {
                return None;
            }
            let mut info = json!({
                "sessionId": id, "cwd": folder, "title": workflow::session_title(&record)
            });
            if let Some(time) = self.store.modified(id) {
                info["updatedAt"] = updates::iso_time(time).into();
            }
            Some(info)
        });
        json!({ "sessions": found.take(MOST).collect::<Vec<_>>() })
    }

    fn project(&mut self, params: &Value) -> Result<PathBuf, Refusal> {
        let chat = &self.session(text(params, "sessionId")?)?.chat;
        let project = chat.project().map(Path::to_path_buf);
        project.ok_or_else(|| (NOT_FOUND, "There is no project".into()))
    }

    /// Start the agent again with other servers.
    fn reconnect(&mut self, params: &Value) -> Result<Value, Refusal> {
        let id = text(params, "sessionId")?;
        if self.session(id)?.chat.busy() {
            let text = "Saved. It takes effect in the next chat, since this one is replying";
            return Err((BAD_PARAMS, text.into()));
        }
        self.connect(id);
        self.mcp(params)
    }

    fn mcp(&mut self, params: &Value) -> Result<Value, Refusal> {
        let chat = &self.session(text(params, "sessionId")?)?.chat;
        let entries = chat.engine.iter().flat_map(|engine| engine.mcp.values());
        let servers = entries.map(|entry| {
            let (state, tools, error) = match &entry.state {
                mcp::State::Ready(tools) => ("ready", *tools, None),
                mcp::State::Failed(error) => ("failed", None, Some(error)),
                mcp::State::Waiting => ("waiting", None, None),
            };
            let scope = match entry.scope {
                Scope::User => "user",
                Scope::Project => "project",
                Scope::Plugin => "plugin",
                Scope::Editor => "editor",
            };
            json!({ "name": entry.name, "scope": scope, "target": entry.target(),
                    "state": state, "tools": tools, "error": error })
        });
        Ok(json!({ "servers": servers.collect::<Vec<_>>() }))
    }

    /// Files that differ from a checkpoint, by default the chat's first.
    fn changes(&mut self, params: &Value) -> Result<Value, Refusal> {
        let id = text(params, "sessionId")?;
        let nothing = || {
            (
                NOT_FOUND,
                "This chat has no earlier state of the files".into(),
            )
        };
        let points = self.session(id)?.chat.checkpoints().ok_or_else(nothing)?;
        let first = points.list(id).first().map(|point| point.id.clone());
        let since = params["checkpoint"].as_str().map(str::to_string).or(first);
        let changes = points
            .changes(&since.ok_or_else(nothing)?)
            .map_err(|error| (INTERNAL, error))?;
        let changes = changes.into_iter().map(|change| {
            json!({ "path": change.path, "oldText": change.before, "newText": change.after })
        });
        Ok(json!({ "changes": changes.collect::<Vec<_>>() }))
    }

    /// Put the files back as they were at a checkpoint.
    fn restore(&mut self, params: &Value) -> Result<Value, Refusal> {
        let id = text(params, "sessionId")?;
        let session = self.session(id)?;
        if session.chat.busy() {
            return Err((
                BAD_PARAMS,
                "Wait for the reply to finish, or stop it first".into(),
            ));
        }
        let points = session.chat.checkpoints();
        let points = points.ok_or_else(|| (NOT_FOUND, "There is no project".to_string()))?;
        let files = points
            .restore(id, text(params, "checkpoint")?)
            .map_err(|error| (INTERNAL, error))?;
        let before = points.list(id).last().map(|point| point.id.clone());
        Ok(json!({ "files": files, "before": before }))
    }

    // ---- Settings of a session ----

    fn options(&self, id: &str) -> Value {
        let Some(session) = self.sessions.get(id) else {
            return json!({});
        };
        let chat = &session.chat;
        let mode = MODES.iter().find(|(_, mode)| *mode == chat.mode);
        let mode = mode.map_or("ask", |(id, _)| *id);
        let modes = MODES.iter().map(
            |(id, mode)| json!({ "value": id, "name": mode.label(), "description": mode.hint() }),
        );
        let providers = compose::available_providers().into_iter().map(|id| {
            json!({ "value": id, "name": compose::provider_name(&id),
                    "description": compose::connects_with(&id) })
        });
        let mut models: Vec<Value> = session
            .models
            .iter()
            .map(|(id, name)| json!({ "value": id, "name": name }))
            .collect();
        // The current one must be on the list, also before it has arrived.
        if !models.iter().any(|model| model["value"] == *chat.model) {
            models.insert(0, json!({ "value": chat.model, "name": chat.model }));
        }
        let effort = self.config.load().reasoning_effort;
        let efforts = ["default"].into_iter().chain(EFFORT_LEVELS);
        let efforts = efforts.map(|level| json!({ "value": level, "name": level }));
        let choice = |id: &str, name: &str, category: &str, now: &str, options: Vec<Value>| {
            json!({ "id": id, "name": name, "category": category, "type": "select",
                    "currentValue": now, "options": options })
        };
        json!({
            "configOptions": [
                choice("mode", "Permissions", "mode", mode, modes.collect()),
                choice("model", "Model", "model", &chat.model, models),
                choice("provider", "Provider", "_provider", &chat.provider_id, providers.collect()),
                choice("effort", "Thinking", "thought_level",
                       effort.as_deref().unwrap_or("default"), efforts.collect()),
            ],
            "modes": {
                "currentModeId": mode,
                "availableModes": MODES.map(|(id, mode)| {
                    json!({ "id": id, "name": mode.label(), "description": mode.hint() })
                }),
            },
        })
    }

    fn set_option(&mut self, id: &str, option: &str, value: &str) -> Result<(), Refusal> {
        let session = self.session(id)?;
        if option == "mode" {
            let mode = MODES.iter().find(|(name, _)| *name == value);
            let (_, mode) = mode.ok_or_else(|| (BAD_PARAMS, format!("no mode {value}")))?;
            session.chat.set_mode(*mode);
            let news = json!({ "sessionUpdate": "current_mode_update", "currentModeId": value });
            update(id, news);
            return Ok(());
        }
        if session.chat.busy() {
            let text = "Wait for the reply to finish, or stop it first".to_string();
            return Err((BAD_PARAMS, text));
        }
        match option {
            "model" => session.chat.model = value.to_string(),
            "effort" => {
                let mut config = self.config.load();
                config.reasoning_effort = match value {
                    "default" => None,
                    level if EFFORT_LEVELS.contains(&level) => Some(level.to_string()),
                    _ => return Err((BAD_PARAMS, format!("no level {value}"))),
                };
                self.save_config(&config)?;
                self.connect(id);
                return Ok(());
            }
            "provider" => {
                if !compose::available_providers().iter().any(|p| p == value) {
                    return Err((BAD_PARAMS, format!("no provider {value}")));
                }
                let before = (session.chat.provider_id.clone(), session.chat.model.clone());
                session.chat.provider_id = value.to_string();
                session.chat.model.clear();
                if let Err(error) = session.chat.connect() {
                    (session.chat.provider_id, session.chat.model) = before;
                    session.refused = session.chat.connect().err();
                    return Err((SIGN_IN_FIRST, error));
                }
                session.refused = None;
                session.models.clear();
                self.load_models(id);
            }
            _ => return Err((BAD_PARAMS, format!("no option {option}"))),
        }
        self.remember_model(id)
    }

    fn remember_model(&mut self, id: &str) -> Result<(), Refusal> {
        let chat = &self.session(id)?.chat;
        let (provider, model) = (chat.provider_id.clone(), chat.model.clone());
        let mut config = self.config.load();
        config.active_provider = Some(provider);
        config.active_model = Some(model).filter(|model| !model.is_empty());
        self.save_config(&config)
    }

    fn save_config(&self, config: &HarxesConfig) -> Result<(), Refusal> {
        let saved = self.config.save(config);
        saved.map_err(|error| (INTERNAL, format!("Could not save settings: {error}")))
    }

    // ---- Turns ----

    /// Where only the server knows its models, a quick first message can come
    /// before they do.
    fn find_model(&mut self, id: &str) -> Result<(), Refusal> {
        let session = self.session(id)?;
        let agent = match &session.chat.engine {
            Some(engine) if session.chat.model.is_empty() => engine.agent.clone(),
            _ => return Ok(()),
        };
        let patience = std::time::Duration::from_secs(10);
        let models = self
            .runtime
            .block_on(async { tokio::time::timeout(patience, agent.models()).await })
            .unwrap_or_else(|_| Err("the models could not be listed in time".into()))
            .map_err(|error| (INTERNAL, error))?;
        if let Some((first, _)) = models.first() {
            self.session(id)?.chat.model.clone_from(first);
        }
        Ok(())
    }

    fn prompt(&mut self, id: &Value, params: &Value) -> Result<(), Refusal> {
        let name = text(params, "sessionId")?.to_string();
        self.find_model(&name)?;
        let session = self.session(&name)?;
        if session.prompt.is_some() {
            return Err((INVALID_REQUEST, "This chat is still replying".into()));
        }
        if let (None, Some(reason)) = (&session.chat.engine, &session.refused) {
            return Err((SIGN_IN_FIRST, reason.clone()));
        }
        if session.chat.model.is_empty() {
            return Err((BAD_PARAMS, "Choose a model first".into()));
        }
        let text = read_prompt(&mut session.chat, &params["prompt"])?;
        let first = session.chat.is_empty();
        session.prompt = Some(id.clone());
        if let Err(error) = self.start(&name, text) {
            self.session(&name)?.prompt = None;
            return Err((INTERNAL, error));
        }
        if first {
            if let Some(record) = self.store.load(&name) {
                let title = workflow::session_title(&record);
                update(
                    &name,
                    json!({ "sessionUpdate": "session_info_update", "title": title }),
                );
            }
        }
        Ok(())
    }

    fn start(&mut self, id: &str, text: String) -> Result<(), String> {
        let turn_id = self.next_id();
        let Some(session) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        let env = Env {
            runtime: &self.runtime,
            events: &self.events.0,
            store: &self.store,
            turn_id,
        };
        session.sent = Sent::new(turn_id);
        session.noted = None;
        if text.trim() == "/compact" {
            session.chat.compact(&env)
        } else {
            session.chat.start(text, &env)
        }
    }

    fn cancel(&mut self, id: &str) {
        self.flush(id);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(prompt) = session.prompt.take() else {
            return;
        };
        session.asked = None;
        let _ = session.chat.stop(&self.store);
        for news in session.sent.interrupted() {
            update(id, news);
        }
        respond(&prompt, Ok(json!({ "stopReason": "cancelled" })));
    }

    /// Pass on what the agent did since the last time.
    fn flush(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(engine) = &session.chat.engine else {
            return;
        };
        if session.chat.turn.as_ref().is_none_or(|t| t.compacting) {
            return;
        }
        let root = session.chat.project().map(Path::to_path_buf);
        let news = match engine.live.lock() {
            Ok(live) => session.sent.news(&live, root.as_deref()),
            Err(_) => return,
        };
        for news in news {
            update(id, news);
        }
        let active = engine.active_tools.lock().map(|active| active.clone());
        let retrying = steps::retry_note(&active.unwrap_or_default());
        if retrying != session.noted {
            session.noted.clone_from(&retrying);
            if let Some(note) = retrying {
                self.notice(id, "info", &note);
            }
        }
    }

    fn poll(&mut self) {
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        // Read before the events: a task that ended has already sent its own.
        let died: Vec<&String> = ids
            .iter()
            .filter(|id| self.sessions[*id].chat.died())
            .collect();
        for id in &ids {
            self.flush(id);
            self.ask(id);
        }
        while let Ok(event) = self.events.1.try_recv() {
            let owner = self.sessions.iter().find(|(_, session)| {
                let turn = session.chat.turn.as_ref();
                turn.is_some_and(|turn| turn.id == event.turn_id)
            });
            if let Some(id) = owner.map(|(id, _)| id.clone()) {
                self.finish(&id, event.outcome);
            }
        }
        for id in died {
            if self.sessions[id].chat.died() {
                let crash = "The agent stopped unexpectedly.".to_string();
                self.finish(id, TurnOutcome::Reply(Err(crash)));
            }
        }
        while let Ok(news) = self.background.1.try_recv() {
            self.background_done(news);
        }
    }

    fn finish(&mut self, id: &str, outcome: TurnOutcome) {
        self.flush(id);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let compacted = matches!(outcome, TurnOutcome::Compacted(_));
        let capped = matches!(&outcome, TurnOutcome::Reply(Ok(result))
            if result.outcome.truncated_by_guardrail);
        let replied = matches!(outcome, TurnOutcome::Reply(Ok(_)));
        session.asked = None;
        let saved = session.chat.finish(outcome, &self.store);
        if let Err(error) = &saved {
            if compacted {
                session.chat.queue.clear();
            }
            if session.chat.error.is_none() {
                session.chat.error = Some(error.clone());
            }
        }
        if replied {
            if let Some(news) = session.sent.rest(session.chat.transcript.last()) {
                update(id, news);
            }
        }
        for news in session.sent.interrupted() {
            update(id, news);
        }
        // Room was made first; now the message itself.
        if compacted && !session.chat.queue.is_empty() {
            let next = session.chat.queue.remove(0);
            match self.start(id, next) {
                Ok(()) => return,
                Err(error) => {
                    if let Some(session) = self.sessions.get_mut(id) {
                        session.chat.error = Some(error);
                    }
                }
            }
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let chat = &mut session.chat;
        let (used, size) = (chat.context_tokens, chat.window());
        let mut usage = json!({ "sessionUpdate": "usage_update", "used": used, "size": size });
        if !chat.on_plan() {
            usage["cost"] = json!({ "amount": chat.cost_usd(), "currency": "USD" });
        }
        update(id, usage);
        let (error, notice) = (chat.error.take(), chat.notice.take());
        let prompt = session.prompt.take();
        if let Some(notice) = notice {
            self.notice(id, "info", &notice);
        }
        let Some(prompt) = prompt else {
            return;
        };
        let result = match error {
            Some(error) if error.contains(copilot::NOT_SIGNED_IN) => Err((SIGN_IN_FIRST, error)),
            Some(error) => Err((INTERNAL, error)),
            None if capped => Ok(json!({ "stopReason": "max_turn_requests" })),
            None => Ok(json!({ "stopReason": "end_turn" })),
        };
        respond(&prompt, result);
    }

    // ---- Approvals ----

    /// Ask the editor about the next step that needs the user's word.
    fn ask(&mut self, id: &str) {
        let request = self.next_id();
        let ours = self.ours;
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(engine) = session.chat.engine.as_ref().filter(|_| session.chat.busy()) else {
            return;
        };
        if let Some(asked) = &session.asked {
            if engine.gate.is_waiting(asked.gate) {
                return;
            }
            // Decided some other way, such as by a change of mode.
            if ours {
                notify("_harxes/answered", json!({ "id": asked.request }));
            }
            session.asked = None;
        }
        let Some(pending) = engine.gate.next_pending() else {
            return;
        };
        let live = engine.live.lock().map(|live| live.messages.clone());
        let root = session.chat.project();
        let (mut call, alone) =
            updates::approval_call(&pending.description, &live.unwrap_or_default(), root);
        if alone {
            call["toolCallId"] = format!("approval-{request}").into();
        }
        let always = match (pending.kind, &pending.command_word) {
            (RequestKind::Edit, _) => Some("Yes, and accept edits in this chat".to_string()),
            (_, Some(word)) => Some(format!("Yes, always allow {}", steps::allow_subject(word))),
            _ => None,
        };
        let mut options = vec![json!({ "optionId": "yes", "name": "Yes", "kind": "allow_once" })];
        options.extend(
            always
                .map(|name| json!({ "optionId": "always", "name": name, "kind": "allow_always" })),
        );
        options.push(json!({ "optionId": "no", "name": "No", "kind": "reject_once" }));
        session.asked = Some(Asked {
            request,
            gate: pending.id,
            kind: pending.kind,
            word: pending.command_word,
            call: call["toolCallId"].as_str().unwrap_or_default().into(),
            alone,
        });
        send(&json!({
            "jsonrpc": "2.0", "id": request, "method": "session/request_permission",
            "params": { "sessionId": id, "toolCall": call, "options": options },
        }));
    }

    /// The editor answered one of our requests.
    fn answered(&mut self, message: &Value) {
        let request = message["id"].as_u64();
        if editor::answered(&self.editor, message) {
            return;
        }
        let found = self
            .sessions
            .iter_mut()
            .find(|(_, s)| request.is_some() && s.asked.as_ref().map(|a| a.request) == request);
        let Some((id, session)) = found else {
            return;
        };
        let (id, Some(asked)) = (id.clone(), session.asked.take()) else {
            return;
        };
        let Some(engine) = &session.chat.engine else {
            return;
        };
        // Anything but a clear yes, an error included, is a no.
        let outcome = &message["result"]["outcome"];
        let choice = outcome["optionId"].as_str();
        let choice = choice.filter(|_| outcome["outcome"] == "selected");
        let allowed = matches!(choice, Some("yes" | "always"));
        // Our extension lets the user change a proposed file before accepting.
        let revised = message["result"]["_meta"]["harxes"]["newText"].as_str();
        let revised = revised.filter(|_| allowed && asked.kind == RequestKind::Edit);
        let revised = revised.map(str::to_string);
        let mut remember = None;
        // The request may be gone, and then nothing must be remembered.
        if engine.gate.answer_with(asked.gate, allowed, revised) && choice == Some("always") {
            if asked.kind == RequestKind::Edit {
                session.chat.set_mode(PermissionMode::AcceptEdits);
                let mode = "accept-edits";
                update(
                    &id,
                    json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode }),
                );
            } else if let Some(word) = asked.word {
                if let Ok(mut known) = engine.decider.allowed_commands.lock() {
                    known.insert(word.clone());
                }
                remember = Some(word);
            }
        }
        if asked.alone {
            let status = if allowed { "completed" } else { "failed" };
            update(
                &id,
                json!({ "sessionUpdate": "tool_call_update",
                        "toolCallId": asked.call, "status": status }),
            );
        }
        if let Some(word) = remember {
            let mut config = self.config.load();
            if !config.allowed_commands.contains(&word) {
                config.allowed_commands.push(word);
                if let Err((_, error)) = self.save_config(&config) {
                    self.notice(&id, "warning", &error);
                }
            }
        }
    }

    // ---- Connecting to a provider ----

    fn start_login(&mut self, id: &Value, params: &Value) -> Result<(), Refusal> {
        let provider = params["methodId"].as_str().or(params["provider"].as_str());
        let provider = provider.ok_or_else(|| (BAD_PARAMS, "provider is missing".to_string()))?;
        let results = self.background.0.clone();
        let pages = results.clone();
        let open = move |page| {
            let _ = pages.send(Background::LoginPage(page));
        };
        let service = match provider {
            "chatgpt" => Some(oauth::Service::ChatGpt),
            "openrouter" => Some(oauth::Service::OpenRouter),
            "litellm" => {
                let address = text(params, "address")?;
                compose::save_litellm(address).map_err(|error| (BAD_PARAMS, error))?;
                Some(oauth::Service::LiteLlm(compose::litellm_endpoint(address)))
            }
            // Its code has to be shown, which only our extension can do.
            "copilot" if self.ours => None,
            _ => return Err((BAD_PARAMS, format!("cannot sign in to {provider}"))),
        };
        self.cancel_login();
        let task = self.runtime.spawn(async move {
            let result = match service {
                Some(service) => oauth::sign_in(&service, open).await,
                None => {
                    let codes = results.clone();
                    let show = move |news| {
                        if let LoginUpdate::DeviceCode { code, url } = news {
                            let _ = codes.send(Background::LoginCode { code, url });
                        }
                    };
                    copilot::sign_in(show).await.map(|account| account.login)
                }
            };
            let _ = results.send(Background::LoginDone(result));
        });
        self.login = Some(Login {
            request: id.clone(),
            task: task.abort_handle(),
        });
        Ok(())
    }

    fn cancel_login(&mut self) {
        if let Some(login) = self.login.take() {
            login.task.abort();
            let text = "The sign-in was cancelled".to_string();
            respond(&login.request, Err((SIGN_IN_FIRST, text)));
        }
    }

    fn save_key(&mut self, params: &Value) -> Result<Value, Refusal> {
        let (provider, key) = (text(params, "provider")?, text(params, "key")?.trim());
        if key.is_empty() {
            return Err((BAD_PARAMS, "The key is empty".into()));
        }
        if let ("litellm", Some(address)) = (provider, params["address"].as_str()) {
            compose::save_litellm(address).map_err(|error| (BAD_PARAMS, error))?;
        }
        let name = match compose::resolve_provider(provider) {
            Ok(compose::ResolvedProvider::Native(found)) => found.api_key_env_var.to_string(),
            Ok(compose::ResolvedProvider::Custom(found)) => found.api_key_env,
            Err(error) => return Err((BAD_PARAMS, error)),
        };
        if name.is_empty() {
            return Err((BAD_PARAMS, format!("{provider} takes no key")));
        }
        EnvSecretsVault
            .set_secret(&name, key)
            .map_err(|error| (INTERNAL, format!("Could not save the key: {error}")))?;
        Ok(json!({}))
    }

    fn background_done(&mut self, news: Background) {
        match news {
            Background::Models(id, provider, result) => {
                let Some(session) = self.sessions.get_mut(&id) else {
                    return;
                };
                if session.chat.provider_id != provider {
                    return;
                }
                match result {
                    Ok(models) => {
                        // LiteLLM has no default model: its proxy names them.
                        if let (true, Some((first, _))) =
                            (session.chat.model.is_empty(), models.first())
                        {
                            session.chat.model.clone_from(first);
                        }
                        session.models = models;
                    }
                    Err(error) => {
                        self.notice(&id, "warning", &error);
                        return;
                    }
                }
                let options = &self.options(&id)["configOptions"];
                update(
                    &id,
                    json!({ "sessionUpdate": "config_option_update", "configOptions": options }),
                );
            }
            Background::LoginPage(page) if self.ours => {
                notify("_harxes/login_page", json!({ "url": page }));
            }
            Background::LoginPage(page) => crate::tui::open_in_browser(&page),
            Background::LoginCode { code, url } => {
                notify("_harxes/login_code", json!({ "code": code, "url": url }));
            }
            Background::LocalProgress(percent) => {
                notify("_harxes/local_progress", json!({ "percent": percent }));
            }
            Background::Local(id, done) => {
                let done = done.map(
                    |done| json!({ "text": done.text, "waits": done.waits, "model": done.model }),
                );
                respond(&id, done.map_err(|error| (BAD_PARAMS, error)));
            }
            Background::LoginDone(result) => {
                let Some(login) = self.login.take() else {
                    return;
                };
                let failed = |error| (SIGN_IN_FIRST, format!("Not signed in: {error}"));
                let result = result.map(|account| json!({ "account": account }));
                respond(&login.request, result.map_err(failed));
                // Chats that were waiting for an account can go on.
                let waiting = self.sessions.iter();
                let waiting = waiting.filter(|(_, s)| !s.chat.busy() && s.chat.engine.is_none());
                let ids: Vec<String> = waiting.map(|(id, _)| id.clone()).collect();
                for id in ids {
                    self.connect(&id);
                }
            }
        }
    }
}

/// The servers an editor brings along.
fn editor_servers(list: &Value) -> HashMap<String, McpServerConfig> {
    let pairs = |value: &Value| {
        let one = |pair: &Value| {
            let part = |key: &str| pair[key].as_str().map(str::to_string);
            Some((part("name")?, part("value")?))
        };
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(one)
            .collect()
    };
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|server| {
        let args = server["args"].as_array().into_iter().flatten();
        let config = McpServerConfig {
            command: server["command"].as_str().unwrap_or_default().into(),
            args: args
                .filter_map(|arg| arg.as_str().map(str::to_string))
                .collect(),
            env: pairs(&server["env"]),
            url: server["url"].as_str().map(str::to_string),
            headers: pairs(&server["headers"]),
        };
        // Older remote servers answer on a second connection, which we lack.
        let known = server["type"] != "sse" && (config.url.is_some() || !config.command.is_empty());
        let name = server["name"].as_str()?.replace("__", "_");
        known.then_some((name, config))
    })
    .collect()
}

/// The message in `blocks`; other content is attached to the chat.
fn read_prompt(chat: &mut Chat, blocks: &Value) -> Result<String, Refusal> {
    let mut words: Vec<String> = Vec::new();
    chat.attachments.clear();
    let root = chat.project().map(Path::to_path_buf).unwrap_or_default();
    for block in blocks.as_array().into_iter().flatten() {
        match block["type"].as_str().unwrap_or_default() {
            "text" => words.push(text(block, "text")?.to_string()),
            "resource_link" => {
                let uri = text(block, "uri")?;
                words.push(match updates::local_path(uri, &root) {
                    Some((path, _)) => format!("@{path}"),
                    None => uri.to_string(),
                });
            }
            "resource" => {
                let resource = &block["resource"];
                let uri = text(resource, "uri")?;
                let label = match updates::local_path(uri, &root) {
                    Some((path, Some(lines))) => format!("code from the editor: {path}, {lines}"),
                    Some((path, None)) => format!("file: {path}"),
                    None => format!("from {uri}"),
                };
                let body = text(resource, "text")?.to_string();
                chat.attachments
                    .push((label.replace(['\n', ']'], " "), body));
            }
            "image" => {
                let marker = attach_image(chat, block).map_err(|error| (BAD_PARAMS, error))?;
                words.push(marker);
            }
            other => return Err((BAD_PARAMS, format!("cannot take {other} content"))),
        }
    }
    let message = words.join(" ");
    if message.trim().is_empty() && chat.attachments.is_empty() {
        return Err((BAD_PARAMS, "The message is empty".into()));
    }
    Ok(message)
}

fn attach_image(chat: &mut Chat, block: &Value) -> Result<String, String> {
    let kind = match block["mimeType"].as_str().unwrap_or_default() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        other => return Err(format!("cannot take {other} images")),
    };
    let data = block["data"].as_str().unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| format!("the image is damaged: {error}"))?;
    // The store takes files, checks them, and keeps its own copy.
    let name = format!("harxes-{}-{}.{kind}", std::process::id(), chat.images.len());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, bytes).map_err(|error| format!("could not read the image: {error}"))?;
    let marker = chat.attach_file(&path);
    let _ = std::fs::remove_file(path);
    marker
}
