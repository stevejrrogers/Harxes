//! Domain service that defines the tool-calling protocol used by the agent
//! loop: which tools exist, how to parse their arguments and how to render a
//! result back into the transcript. Keeps model-facing conventions out of the
//! application usecase layer.

use crate::domain::value_objects::{ToolCall, ToolSpec};

/// Identifiers of the tools the agent may invoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolId {
    Bash,
    Read,
    Write,
    Search,
    Glob,
    Edit,
    Agent,
    Todo,
}

impl ToolId {
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolId::Bash => "Bash",
            ToolId::Read => "Read",
            ToolId::Write => "Write",
            ToolId::Search => "Search",
            ToolId::Glob => "Glob",
            ToolId::Edit => "Edit",
            ToolId::Agent => "Agent",
            ToolId::Todo => "Todo",
        }
    }
    pub fn parse(name: &str) -> Option<ToolId> {
        match name {
            "Bash" | "bash" => Some(ToolId::Bash),
            "Read" | "read" => Some(ToolId::Read),
            "Write" | "write" => Some(ToolId::Write),
            "Search" | "search" => Some(ToolId::Search),
            "Glob" | "glob" => Some(ToolId::Glob),
            "Edit" | "edit" => Some(ToolId::Edit),
            "Agent" | "agent" | "Task" => Some(ToolId::Agent),
            "Todo" | "todo" | "TodoWrite" => Some(ToolId::Todo),
            _ => None,
        }
    }
}

/// Type-safe argument payloads for each tool.
#[derive(Debug)]
pub enum ParsedArgs {
    Bash {
        command: String,
        /// Must run outside the sandbox.
        unrestricted: bool,
    },
    Read {
        path: String,
        /// First line to return, counting from 1.
        offset: usize,
        limit: usize,
    },
    Write {
        path: String,
        content: String,
    },
    Search {
        query: String,
        path: Option<String>,
        max_results: usize,
    },
    Glob {
        pattern: String,
    },
    Edit {
        path: String,
        old_string: String,
        new_string: String,
    },
    Agent {
        description: String,
        prompt: String,
        /// Name of the kind of agent, when one was chosen.
        kind: Option<String>,
    },
    /// The agent's checklist, replaced as a whole on every call.
    Todo {
        items: Vec<TodoItem>,
    },
    /// Arguments did not parse or a required key is missing. The reason goes
    /// back to the model as the tool result so it can correct itself.
    Invalid {
        reason: String,
    },
}

/// One step of the agent's visible checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

pub const TODO_DESCRIPTION: &str = "Show the user a checklist of the steps for the current task. Only for long work: several separate parts that take many minutes. Never for one fix, one feature or one refactoring. Send the full list each time, keep exactly one item in_progress, and always send it in the same reply as the calls that do the next part, never alone.";

pub fn todo_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                    },
                    "required": ["text", "status"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["items"],
        "additionalProperties": false
    })
}

/// Read a checklist out of raw `Todo` arguments. None when malformed.
pub fn parse_todo(raw: &str) -> Option<Vec<TodoItem>> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    value
        .get("items")?
        .as_array()?
        .iter()
        .map(|item| {
            Some(TodoItem {
                text: item.get("text")?.as_str()?.to_string(),
                status: match item.get("status")?.as_str()? {
                    "pending" => TodoStatus::Pending,
                    "in_progress" => TodoStatus::InProgress,
                    "completed" => TodoStatus::Completed,
                    _ => return None,
                },
            })
        })
        .collect()
}

/// Lines `Read` returns when the model gives no limit.
pub const READ_LINES: usize = 2_000;

pub const GLOB_DESCRIPTION: &str = "Find files by name pattern, such as '*.rs' or 'src/**/*.{ts,tsx}'. Returns workspace-relative paths, most recently changed first.";

pub fn glob_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "pattern": { "type": "string", "description": "Workspace-relative pattern with *, **, ? and {a,b}. A bare name matches in any folder." }
        },
        "required": ["pattern"],
        "additionalProperties": false
    })
}

/// Longest tool output handed to the model, in characters.
const MAX_TOOL_OUTPUT: usize = 30_000;

/// Keep the head and tail of oversized tool output: errors and summaries sit
/// at the ends, and one huge log must not fill the context window.
pub fn clip_output(output: String) -> String {
    let total = output.chars().count();
    if total <= MAX_TOOL_OUTPUT {
        return output;
    }
    let half = MAX_TOOL_OUTPUT / 2;
    let head: String = output.chars().take(half).collect();
    let tail: String = output.chars().skip(total - half).collect();
    format!(
        "{head}\n\n[... {} characters omitted; narrow the command or read a smaller part ...]\n\n{tail}",
        total - 2 * half
    )
}

pub const BASH_DESCRIPTION: &str = "Run a shell command in the project and capture its output. It may first run in a sandbox where the home folder is hidden, writing is limited, and only programs that use HTTPS_PROXY reach the network.";

pub fn bash_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "command": { "type": "string" },
            "unrestricted": { "type": "boolean", "description": "Skip the sandbox, which can mean asking the user. Only for a command that cannot use the proxy, writes outside the project, or was stopped by the sandbox." }
        },
        "required": ["command"],
        "additionalProperties": false
    })
}

/// Ends the id of a command that an edit asked for with `then`.
pub const FOLLOW_UP: &str = "-then";

/// The calls with each edit's `then` as a command of its own, so that it is
/// shown, approved and confined like any other.
pub fn with_follow_ups(calls: Vec<ToolCall>) -> Vec<ToolCall> {
    let mut all = Vec::with_capacity(calls.len());
    for mut call in calls {
        let edits = matches!(
            ToolId::parse(&call.name),
            Some(ToolId::Edit | ToolId::Write)
        );
        let args = serde_json::from_str::<serde_json::Value>(&call.arguments).ok();
        let mut args = args.filter(|args| edits && args.get("then").is_some());
        let then = args
            .as_mut()
            .and_then(|args| args.as_object_mut()?.remove("then"));
        if let Some(args) = args {
            call.arguments = args.to_string();
        }
        let id = format!("{}{FOLLOW_UP}", call.id);
        all.push(call);
        let command = then.as_ref().and_then(|then| then.as_str());
        if let Some(command) = command.filter(|command| !command.trim().is_empty()) {
            all.push(ToolCall {
                id,
                name: ToolId::Bash.as_str().into(),
                arguments: serde_json::json!({ "command": command }).to_string(),
            });
        }
    }
    all
}

/// The full set of tool specifications offered to the model.
pub fn all_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new("Bash", BASH_DESCRIPTION).with_parameters(bash_parameters()),
        ToolSpec::new("Read", "Read a file from disk by path; images are shown to you, and notebooks (.ipynb) as cells that start with a line like `# %% [code] 2`. Edit and Write take that form too; a new cell has no number. Long files come in parts: pass offset and limit to read a given range of lines.")
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 1, "description": "First line to read, counting from 1." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Most lines to return; 2000 when left out." }
                },
                "required": ["path"],
                "additionalProperties": false
            })),
        ToolSpec::new("Write", "Write content to a file on disk after showing a diff for approval.")
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "then": { "type": "string", "description": "Command to run once this change is made, such as its test. Give it with the last edit of a change: it saves the user a wait." }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            })),
        ToolSpec::new(
            "Search",
            "Search for literal text in workspace text files. Large or binary files and common generated directories may be skipped; optionally limit to a relative path.",
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Literal text to find." },
                "path": { "type": "string", "description": "Optional workspace-relative file or directory." },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 200 }
            },
            "required": ["query"],
            "additionalProperties": false
        })),
        ToolSpec::new("Glob", GLOB_DESCRIPTION).with_parameters(glob_parameters()),
        ToolSpec::new(
            "Edit",
            "Apply a unique exact text patch to a workspace file. The proposed diff will be shown for approval before writing.",
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path." },
                "old_string": { "type": "string", "description": "Exact existing text to replace; must match once." },
                "new_string": { "type": "string", "description": "Replacement text." },
                "then": { "type": "string", "description": "Command to run once this change is made, such as its test. Give it with the last edit of a change: it saves the user a wait." }
            },
            "required": ["path", "old_string", "new_string"],
            "additionalProperties": false
        })),
        ToolSpec::new(
            "Agent",
            "Launch a subagent for an independent subtask. It gets its own fresh context, the same tools (except Agent), and returns only its final report — use it for parallelizable or context-heavy work like wide searches or isolated verifications.",
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "3-6 word label shown to the user." },
                "prompt": { "type": "string", "description": "Complete, self-contained task brief: the subagent sees nothing else." }
            },
            "required": ["description", "prompt"],
            "additionalProperties": false
        })),
        ToolSpec::new("Todo", TODO_DESCRIPTION).with_parameters(todo_parameters()),
    ]
}

/// Parse raw tool-call arguments into a typed payload. Model arguments may be
/// a JSON object (OpenAI-style) or a plain string; JSON fields win.
pub fn parse_args(tool: ToolId, raw: &str) -> ParsedArgs {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(obj) = v.as_object() {
            match tool {
                ToolId::Todo => {
                    return match parse_todo(raw) {
                        Some(items) => ParsedArgs::Todo { items },
                        None => ParsedArgs::Invalid {
                            reason: "Todo requires 'items', each with 'text' and a 'status' of pending, in_progress or completed".into(),
                        },
                    };
                }
                ToolId::Bash => {
                    return match obj.get("command").and_then(|x| x.as_str()) {
                        Some(command) => ParsedArgs::Bash {
                            command: command.to_string(),
                            unrestricted: obj.get("unrestricted") == Some(&true.into()),
                        },
                        None => ParsedArgs::Invalid {
                            reason: "Bash requires a string 'command' argument".into(),
                        },
                    };
                }
                ToolId::Read => {
                    let number = |key: &str, default: usize| {
                        obj.get(key)
                            .and_then(serde_json::Value::as_u64)
                            .and_then(|value| usize::try_from(value).ok())
                            .unwrap_or(default)
                            .max(1)
                    };
                    return match obj.get("path").and_then(|x| x.as_str()) {
                        Some(path) => ParsedArgs::Read {
                            path: path.to_string(),
                            offset: number("offset", 1),
                            limit: number("limit", READ_LINES),
                        },
                        None => ParsedArgs::Invalid {
                            reason: "Read requires a string 'path' argument".into(),
                        },
                    };
                }
                ToolId::Write => {
                    let path = obj.get("path").and_then(|x| x.as_str());
                    let content = obj.get("content").and_then(|x| x.as_str());
                    return match (path, content) {
                        (Some(path), Some(content)) => ParsedArgs::Write {
                            path: path.to_string(),
                            content: content.to_string(),
                        },
                        _ => ParsedArgs::Invalid {
                            reason: "Write requires string 'path' and 'content' arguments".into(),
                        },
                    };
                }
                ToolId::Search => {
                    let Some(query) = obj.get("query").and_then(|x| x.as_str()) else {
                        return ParsedArgs::Invalid {
                            reason: "Search requires a string 'query' argument".into(),
                        };
                    };
                    let path = obj.get("path").and_then(|x| x.as_str()).map(str::to_string);
                    let max_results = obj
                        .get("max_results")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or(50);
                    return ParsedArgs::Search {
                        query: query.to_string(),
                        path,
                        max_results,
                    };
                }
                ToolId::Glob => {
                    return match obj.get("pattern").and_then(|x| x.as_str()) {
                        Some(pattern) => ParsedArgs::Glob {
                            pattern: pattern.to_string(),
                        },
                        None => ParsedArgs::Invalid {
                            reason: "Glob requires a string 'pattern' argument".into(),
                        },
                    };
                }
                ToolId::Edit => {
                    let path = obj.get("path").and_then(|x| x.as_str());
                    let old_string = obj.get("old_string").and_then(|x| x.as_str());
                    let new_string = obj.get("new_string").and_then(|x| x.as_str());
                    return match (path, old_string, new_string) {
                        (Some(path), Some(old_string), Some(new_string)) => ParsedArgs::Edit {
                            path: path.to_string(),
                            old_string: old_string.to_string(),
                            new_string: new_string.to_string(),
                        },
                        _ => ParsedArgs::Invalid {
                            reason: "Edit requires string 'path', 'old_string' and 'new_string'"
                                .into(),
                        },
                    };
                }
                ToolId::Agent => {
                    let description = obj
                        .get("description")
                        .and_then(|x| x.as_str())
                        .unwrap_or("subtask");
                    let prompt = obj.get("prompt").and_then(|x| x.as_str()).unwrap_or(raw);
                    return ParsedArgs::Agent {
                        description: description.to_string(),
                        prompt: prompt.to_string(),
                        kind: v["agent"]
                            .as_str()
                            .filter(|kind| !kind.is_empty())
                            .map(str::to_string),
                    };
                }
            }
        }
    }

    match tool {
        ToolId::Bash => ParsedArgs::Bash {
            command: raw.trim().to_string(),
            unrestricted: false,
        },
        ToolId::Read => ParsedArgs::Read {
            path: raw.trim().to_string(),
            offset: 1,
            limit: READ_LINES,
        },
        ToolId::Write => {
            let (path, content) = match raw.split_once('\n') {
                Some((p, c)) => (p.trim().to_string(), c.to_string()),
                None => (raw.trim().to_string(), String::new()),
            };
            ParsedArgs::Write { path, content }
        }
        ToolId::Search => ParsedArgs::Search {
            query: raw.trim().to_string(),
            path: None,
            max_results: 50,
        },
        ToolId::Agent => ParsedArgs::Agent {
            description: "subtask".to_string(),
            prompt: raw.trim().to_string(),
            kind: None,
        },
        ToolId::Glob => ParsedArgs::Glob {
            pattern: raw.trim().to_string(),
        },
        ToolId::Edit => ParsedArgs::Edit {
            path: raw.trim().to_string(),
            old_string: String::new(),
            new_string: String::new(),
        },
        ToolId::Todo => ParsedArgs::Invalid {
            reason: "Todo requires a JSON object with 'items'".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_items_parse_and_reject_unknown_status() {
        let items = parse_todo(r#"{"items":[{"text":"a","status":"in_progress"}]}"#).unwrap();
        assert_eq!(items[0].status, TodoStatus::InProgress);
        assert!(parse_todo(r#"{"items":[{"text":"a","status":"later"}]}"#).is_none());
        assert!(matches!(
            parse_args(ToolId::Todo, "{}"),
            ParsedArgs::Invalid { .. }
        ));
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let clipped = clip_output(format!("start{}end", "é".repeat(MAX_TOOL_OUTPUT)));
        assert!(clipped.starts_with("start") && clipped.ends_with("end"));
        assert!(clipped.contains("characters omitted"));
        assert_eq!(clip_output("short".into()), "short");
    }

    #[test]
    fn parse_json_bash_args() {
        match parse_args(ToolId::Bash, r#"{"command":"echo hi"}"#) {
            ParsedArgs::Bash { command, .. } => assert_eq!(command, "echo hi"),
            _ => panic!("expected bash"),
        }
    }

    #[test]
    fn parse_json_write_args() {
        match parse_args(ToolId::Write, r#"{"path":"a.txt","content":"hello"}"#) {
            ParsedArgs::Write { path, content } => {
                assert_eq!(path, "a.txt");
                assert_eq!(content, "hello");
            }
            _ => panic!("expected write"),
        }
    }

    #[test]
    fn parse_plain_string_fallback() {
        match parse_args(ToolId::Read, "src/main.rs") {
            ParsedArgs::Read {
                path,
                offset,
                limit,
            } => {
                assert_eq!(path, "src/main.rs");
                assert_eq!((offset, limit), (1, READ_LINES));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn parse_json_search_and_edit_args() {
        match parse_args(
            ToolId::Search,
            r#"{"query":"TODO","path":"src","max_results":12}"#,
        ) {
            ParsedArgs::Search {
                query,
                path,
                max_results,
            } => {
                assert_eq!(query, "TODO");
                assert_eq!(path.as_deref(), Some("src"));
                assert_eq!(max_results, 12);
            }
            _ => panic!("expected search"),
        }
        match parse_args(
            ToolId::Edit,
            r#"{"path":"src/lib.rs","old_string":"old","new_string":"new"}"#,
        ) {
            ParsedArgs::Edit {
                path,
                old_string,
                new_string,
            } => {
                assert_eq!(path, "src/lib.rs");
                assert_eq!(old_string, "old");
                assert_eq!(new_string, "new");
            }
            _ => panic!("expected edit"),
        }
    }
}
