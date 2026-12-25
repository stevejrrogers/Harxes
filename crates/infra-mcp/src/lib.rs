//! MCP (Model Context Protocol) client.
//!
//! Speaks JSON-RPC 2.0 with each configured server: a child process, over
//! newline-delimited JSON on stdin/stdout, or a remote one over HTTP. Tools from every server are
//! exposed to the agent as `mcp__<server>__<tool>`.

mod remote;

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Arc;

use base64::prelude::{Engine as _, BASE64_STANDARD};
use harxes_core_domain::domain::value_objects::ToolSpec;
use harxes_core_domain::ports::{ToolBackendPort, ToolReply};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command};
use std::sync::Mutex;

/// `~/.harxes/mcp.json`:
/// `{ "servers": { "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] } } }`
/// or `{ "servers": { "docs": { "url": "https://...", "headers": { "Authorization": "Bearer ${TOKEN}" } } } }`.
/// Other tools call the outer name `mcpServers`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default, alias = "mcpServers")]
    pub servers: HashMap<String, McpServerConfig>,
}

/// `${NAME}` in arguments, variables and headers stands for an environment
/// variable, so that no key has to be written into the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Address of a remote server, instead of a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl McpServerConfig {
    /// With environment variables filled in.
    pub fn filled(&self) -> Self {
        let all = |map: &BTreeMap<String, String>| {
            let fill_one = |(name, value): (&String, &String)| (name.clone(), fill(value));
            map.iter().map(fill_one).collect()
        };
        Self {
            command: self.command.clone(),
            args: self.args.iter().map(|arg| fill(arg)).collect(),
            env: all(&self.env),
            url: self.url.as_deref().map(fill),
            headers: all(&self.headers),
        }
    }
}

fn fill(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        out.push_str(before);
        let Some((name, end)) = after.split_once('}') else {
            out.push_str("${");
            rest = after;
            continue;
        };
        out.push_str(&std::env::var(name).unwrap_or_default());
        rest = end;
    }
    out + rest
}

pub fn load_config(path: &std::path::Path) -> Option<McpConfig> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Compose an exposed tool name. Also the parsing contract: see [`split_name`].
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

/// Split an exposed name back into (server, tool).
pub fn split_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("mcp__")?;
    rest.split_once("__")
}

/// How a server is reached.
enum Link {
    Process(Connection),
    Remote(remote::Remote),
}

impl Link {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Process(connection) => connection.request(method, params),
            Self::Remote(remote) => remote.request(method, params),
        }
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        match self {
            Self::Process(connection) => connection.notify(method),
            Self::Remote(remote) => remote.notify(method),
        }
    }
}

struct Connection {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // std::process children are not killed on drop; reap explicitly so a
        // failed handshake doesn't leak a server process.
        let _ = self._child.kill();
        let _ = self._child.wait();
    }
}

impl Connection {
    /// One JSON-RPC round trip (newline-delimited). Notifications from the
    /// server are skipped until our response id comes back. Blocking I/O: MCP
    /// calls are rare enough that holding the executor briefly is fine here.
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .map_err(|e| format!("mcp write: {e}"))?;
        self.stdin.flush().map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            if std::time::Instant::now() > deadline {
                return Err("mcp server did not answer within 120s".into());
            }
            let mut buf = String::new();
            let n = self
                .stdout
                .read_line(&mut buf)
                .map_err(|e| format!("mcp read: {e}"))?;
            if n == 0 {
                return Err("mcp server closed its stdout".into());
            }
            let Ok(msg) = serde_json::from_str::<Value>(&buf) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                // A server-initiated request (ping, roots/list) must get an
                // answer or some servers deadlock waiting on it.
                if msg.get("method").is_some() {
                    if let Some(req_id) = msg.get("id").cloned() {
                        if !req_id.is_null() {
                            let reply = json!({
                                "jsonrpc": "2.0", "id": req_id,
                                "error": {"code": -32601, "message": "not supported by harxes"}
                            });
                            let mut line = reply.to_string();
                            line.push('\n');
                            let _ = self.stdin.write_all(line.as_bytes());
                            let _ = self.stdin.flush();
                        }
                    }
                }
                continue; // notification or unrelated message
            }
            if let Some(err) = msg.get("error") {
                return Err(err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("mcp error")
                    .to_string());
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": method})).unwrap();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())
    }
}

struct Server {
    config: McpServerConfig,
    /// Tools cached from the handshake.
    conn: Mutex<Option<Link>>,
    tools: std::sync::Mutex<Vec<ToolSpec>>,
}

/// All configured MCP servers behind one [`ToolBackendPort`].
pub struct McpBackend {
    servers: HashMap<String, Arc<Server>>,
    failures: BTreeMap<String, String>,
}

impl McpBackend {
    /// Connects to every configured server eagerly (so tool specs are known
    /// when the agent declares its tools). Servers that fail to start are
    /// skipped with a message on stderr.
    pub fn connect(config: McpConfig) -> Self {
        let (mut servers, mut failures) = (HashMap::new(), BTreeMap::new());
        for (name, sc) in config.servers {
            let server = Arc::new(Server {
                config: sc,
                conn: Mutex::new(None),
                tools: std::sync::Mutex::new(Vec::new()),
            });
            match Self::handshake(&name, &server) {
                Ok(()) => {
                    servers.insert(name, server);
                }
                Err(e) => {
                    // The Drop impl on Server kills a connected child; a child
                    // that failed mid-handshake was dropped with Connection.
                    eprintln!("harxes : mcp server '{name}' skipped : {e}");
                    failures.insert(name, e);
                }
            }
        }
        Self { servers, failures }
    }

    /// Each server by name, with how many tools it has or why it failed.
    pub fn status(&self) -> BTreeMap<String, Result<usize, String>> {
        let running = self.servers.iter().map(|(name, server)| {
            let tools = server.tools.lock().map_or(0, |tools| tools.len());
            (name.clone(), Ok(tools))
        });
        let failed = self.failures.iter();
        running
            .chain(failed.map(|(name, error)| (name.clone(), Err(error.clone()))))
            .collect()
    }

    fn handshake(name: &str, server: &Arc<Server>) -> Result<(), String> {
        let config = server.config.filled();
        let mut conn = match &config.url {
            Some(url) => Link::Remote(remote::Remote::new(url, &config.headers)?),
            None => Link::Process(Self::spawn(&config)?),
        };
        conn.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "harxes", "version": env!("CARGO_PKG_VERSION")}
            }),
        )?;
        conn.notify("notifications/initialized")?;
        let listed = conn.request("tools/list", json!({}))?;
        let mut specs = Vec::new();
        if let Some(tools) = listed.get("tools").and_then(Value::as_array) {
            for t in tools {
                let Some(tool) = t.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let parameters = t.get("inputSchema").cloned().unwrap_or(json!({
                    "type": "object", "properties": {}
                }));
                specs.push(ToolSpec {
                    id: tool_name(name, tool),
                    description,
                    parameters,
                });
            }
        }
        *server.tools.lock().unwrap() = specs;
        *server.conn.lock().unwrap() = Some(conn);
        Ok(())
    }

    fn spawn(config: &McpServerConfig) -> Result<Connection, String> {
        let mut child = Command::new(&config.command)
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", config.command))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        Ok(Connection {
            _child: child,
            stdin,
            stdout,
            next_id: 0,
        })
    }
}

#[async_trait::async_trait]
impl ToolBackendPort for McpBackend {
    fn tool_specs(&self) -> Vec<ToolSpec> {
        self.servers
            .values()
            .flat_map(|s| s.tools.lock().unwrap().clone())
            .collect()
    }

    fn owns(&self, name: &str) -> bool {
        split_name(name).is_some_and(|(server, _)| self.servers.contains_key(server))
    }

    async fn call_tool(&self, name: &str, arguments: &str) -> ToolReply {
        let Some((server_name, tool)) = split_name(name) else {
            return format!("not an mcp tool: {name}").into();
        };
        let Some(server) = self.servers.get(server_name) else {
            return format!("unknown mcp server: {server_name}").into();
        };
        let args: Value = match serde_json::from_str(arguments) {
            Ok(v) => v,
            Err(e) => {
                return format!("invalid arguments for {name}: {e}").into();
            }
        };
        let mut guard = server.conn.lock().unwrap();
        let Some(conn) = guard.as_mut() else {
            return format!("mcp server '{server_name}' is not connected").into();
        };
        match conn.request("tools/call", json!({"name": tool, "arguments": args})) {
            Ok(result) => {
                // MCP returns { content: [{type:"text", text:"..."} or
                // {type:"image", data:"<base64>"}], isError? }
                let mut out = String::new();
                let mut images = Vec::new();
                if let Some(items) = result.get("content").and_then(Value::as_array) {
                    for item in items {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(text);
                        }
                        if item.get("type").and_then(Value::as_str) == Some("image") {
                            let data = item.get("data").and_then(Value::as_str);
                            images.extend(data.and_then(|data| BASE64_STANDARD.decode(data).ok()));
                        }
                    }
                }
                if out.is_empty() && images.is_empty() {
                    out = result.to_string();
                }
                if result.get("isError").and_then(Value::as_bool) == Some(true) {
                    out = format!("mcp tool error: {out}");
                }
                ToolReply { text: out, images }
            }
            Err(e) => format!("mcp call failed: {e}").into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        let n = tool_name("fs", "read_file");
        assert_eq!(n, "mcp__fs__read_file");
        assert_eq!(split_name(&n), Some(("fs", "read_file")));
        assert_eq!(split_name("Bash"), None);
    }

    #[test]
    fn config_parses() {
        let cfg: McpConfig = serde_json::from_str(
            r#"{"servers":{"fs":{"command":"npx","args":["-y","server-fs","."]}}}"#,
        )
        .unwrap();
        assert_eq!(cfg.servers["fs"].command, "npx");
        assert_eq!(cfg.servers["fs"].args.len(), 3);
        let text = r#"{"mcpServers":{"a":{"type":"http","url":"https://a.dev/${HOME}","headers":{"X":"${NOT_SET_HERE}y${"}}}}"#;
        let cfg: McpConfig = serde_json::from_str(text).unwrap();
        let filled = cfg.servers["a"].filled();
        assert!(!filled.url.unwrap().contains('$'));
        assert_eq!(filled.headers["X"], "y${");
    }

    /// End-to-end against a scripted MCP server written in Python: handshake,
    /// tools/list, tools/call.
    #[tokio::test]
    async fn speaks_mcp_to_a_scripted_server() {
        let script = r#"
import sys, json
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    m = json.loads(line)
    if m.get("method") == "initialize":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"serverInfo":{"name":"fake"}}})
    elif m.get("method") == "tools/list":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"tools":[{"name":"echo","description":"echoes","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}})
    elif m.get("method") == "tools/call":
        text = m["params"]["arguments"].get("text","")
        send({"jsonrpc":"2.0","id":m["id"],"result":{"content":[{"type":"text","text":"echo: "+text}]}})
"#;
        let config = McpConfig {
            servers: HashMap::from([(
                "fake".to_string(),
                McpServerConfig {
                    command: "python3".into(),
                    args: vec!["-c".into(), script.into()],
                    ..Default::default()
                },
            )]),
        };
        let backend = McpBackend::connect(config);
        let specs = backend.tool_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "mcp__fake__echo");
        assert!(backend.owns("mcp__fake__echo"));
        assert!(!backend.owns("Bash"));
        let out = backend
            .call_tool("mcp__fake__echo", r#"{"text":"hi"}"#)
            .await;
        assert_eq!(out.text, "echo: hi");
    }
}
