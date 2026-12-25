//! Tools that only the editor can run: it knows the errors its language
//! servers found, and what happened in its terminal.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harxes_core_domain::domain::value_objects::ToolSpec;
use harxes_core_domain::ports::{ToolApproval, ToolBackendPort, ToolReply};
use serde_json::{json, Value};
use tokio::sync::oneshot;

/// Calls the editor has not answered yet, by the id of our request.
pub type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

pub struct EditorTools {
    waiting: Waiting,
}

impl EditorTools {
    pub fn new(waiting: Waiting) -> Self {
        Self { waiting }
    }
}

/// Pass on the editor's answer. False when it answers something else.
pub fn answered(waiting: &Waiting, message: &Value) -> bool {
    let Some(id) = message["id"].as_str() else {
        return false;
    };
    let call = waiting.lock().ok().and_then(|mut all| all.remove(id));
    call.is_some_and(|call| call.send(message.clone()).is_ok())
}

#[async_trait::async_trait]
impl ToolBackendPort for EditorTools {
    fn tool_specs(&self) -> Vec<ToolSpec> {
        let problems = "List the errors and warnings the editor shows, from its compilers and linters. Use it to check your edits.";
        let terminal = "Read the latest commands the user ran in the editor's terminal, with their output. Use it when the user refers to them.";
        vec![
            ToolSpec::new("Problems", problems).with_parameters(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Only this file; all when left out." }
                },
                "additionalProperties": false
            })),
            ToolSpec::new("Terminal", terminal).with_parameters(json!({
                "type": "object", "properties": {}, "additionalProperties": false
            })),
        ]
    }

    fn owns(&self, name: &str) -> bool {
        matches!(name, "Problems" | "Terminal")
    }

    fn approval(&self, name: &str, _arguments: &str) -> Option<ToolApproval> {
        (name == "Terminal").then(|| ToolApproval {
            description: crate::steps::TERMINAL_QUESTION.into(),
            allow_key: name.into(),
        })
    }

    async fn call_tool(&self, name: &str, arguments: &str) -> ToolReply {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = format!("tool-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let (answer, answers) = oneshot::channel();
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.insert(id.clone(), answer);
        }
        let arguments: Value = serde_json::from_str(arguments).unwrap_or_default();
        super::send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "_harxes/tool",
            "params": { "name": name, "arguments": arguments },
        }));
        let reply = tokio::time::timeout(Duration::from_secs(20), answers).await;
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.remove(&id);
        }
        let reply = match reply {
            Ok(Ok(reply)) => reply,
            _ => return "tool error: the editor did not answer".to_string().into(),
        };
        match reply["result"]["text"].as_str() {
            Some(text) => text.to_string().into(),
            None => {
                let why = reply["error"]["message"].as_str().unwrap_or("no result");
                format!("tool error: {why}").into()
            }
        }
    }
}
