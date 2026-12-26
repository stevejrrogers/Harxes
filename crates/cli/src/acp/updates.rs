//! What the agent does, in the words of the protocol.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use harxes_core_domain::domain::services::tool_protocol::{parse_todo, TodoStatus};
use harxes_core_domain::domain::value_objects::{Message, Role, ToolCall};
use serde_json::{json, Value};

use crate::ui::LiveTurn;
use crate::{steps, workflow};

/// How much of a running turn the editor has been told.
#[derive(Default)]
pub struct Sent {
    turn: u64,
    /// Finished steps, and bytes of the text being written.
    steps: usize,
    text: usize,
    message: u64,
    /// The last finished step was an answer, told in full.
    answered: bool,
    /// Calls without a result yet: id and tool.
    open: Vec<(String, String)>,
}

impl Sent {
    pub fn new(turn: u64) -> Self {
        Self {
            turn,
            ..Self::default()
        }
    }

    fn speak(&self, text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": format!("{}-{}", self.turn, self.message),
            "content": { "type": "text", "text": text },
        })
    }

    /// What is new since the last call.
    pub fn news(&mut self, live: &LiveTurn, root: Option<&Path>) -> Vec<Value> {
        let mut news = Vec::new();
        for message in live.messages.iter().skip(self.steps) {
            self.step(message, root, &mut news);
        }
        self.steps = live.messages.len();
        if let Some(more) = live.text.get(self.text..).filter(|more| !more.is_empty()) {
            news.push(self.speak(more));
            self.text = live.text.len();
        }
        news
    }

    fn step(&mut self, message: &Message, root: Option<&Path>, news: &mut Vec<Value>) {
        match message.role {
            Role::Assistant => {
                // Most of its text has been sent while it was written.
                if let Some(more) = message.content.get(self.text..) {
                    if !more.trim().is_empty() {
                        news.push(self.speak(more));
                    }
                }
                self.text = 0;
                self.message += 1;
                self.answered = message.tool_calls.is_empty();
                for call in &message.tool_calls {
                    if let Some(items) = todo(call) {
                        news.push(items);
                        continue;
                    }
                    let mut shown = describe(call, root);
                    shown["sessionUpdate"] = "tool_call".into();
                    shown["status"] = "in_progress".into();
                    news.push(shown);
                    self.open.push((call.id.clone(), call.name.clone()));
                }
            }
            Role::Tool => {
                let id = message.tool_call_id.as_deref().unwrap_or_default();
                let Some(index) = self.open.iter().position(|(open, _)| open == id) else {
                    return;
                };
                let (_, name) = self.open.remove(index);
                news.push(result(id, &name, &message.content));
            }
            _ => {}
        }
    }

    /// The end of the final answer, if it was not streamed.
    pub fn rest(&mut self, last: Option<&Message>) -> Option<Value> {
        let last = last.filter(|m| m.role == Role::Assistant && m.tool_calls.is_empty())?;
        let more = last.content.get(self.text..)?;
        if more.trim().is_empty() || self.answered {
            return None;
        }
        let news = self.speak(more);
        self.text = last.content.len();
        Some(news)
    }

    /// Steps that will not get a result any more.
    pub fn interrupted(&mut self) -> Vec<Value> {
        let open = std::mem::take(&mut self.open);
        let ended = |(id, _): (String, String)| json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "failed" });
        open.into_iter().map(ended).collect()
    }
}

/// A saved conversation, from the start.
pub fn replay(transcript: &[Message], root: Option<&Path>) -> Vec<Value> {
    let mut sent = Sent::default();
    let mut news = Vec::new();
    for (index, message) in transcript.iter().enumerate() {
        if message.role == Role::User {
            sent.open.clear();
            news.push(json!({
                "sessionUpdate": "user_message_chunk",
                "messageId": format!("user-{index}"),
                "content": { "type": "text", "text": workflow::typed_text(&message.content) },
            }));
        } else {
            sent.step(message, root, &mut news);
        }
    }
    news.extend(sent.interrupted());
    news
}

fn todo(call: &ToolCall) -> Option<Value> {
    let items = (call.name == "Todo").then(|| parse_todo(&call.arguments))??;
    let entries: Vec<Value> = items
        .iter()
        .map(|item| {
            let status = match item.status {
                TodoStatus::Pending => "pending",
                TodoStatus::InProgress => "in_progress",
                TodoStatus::Completed => "completed",
            };
            json!({ "content": item.text, "priority": "medium", "status": status })
        })
        .collect();
    Some(json!({ "sessionUpdate": "plan", "entries": entries }))
}

/// A step as the editor should show it.
fn describe(call: &ToolCall, root: Option<&Path>) -> Value {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let arg = |key: &str| args[key].as_str().unwrap_or_default();
    let (kind, subject) = match call.name.as_str() {
        "Bash" => ("execute", arg("command")),
        "Read" => ("read", arg("path")),
        "Write" | "Edit" => ("edit", arg("path")),
        "Search" => ("search", arg("query")),
        "Glob" => ("search", arg("pattern")),
        "Fetch" => ("fetch", arg("url")),
        "WebSearch" => ("fetch", arg("query")),
        "Agent" => ("think", arg("description")),
        "GenerateImage" => ("other", arg("path")),
        "Problems" => ("read", ""),
        "Terminal" => ("read", ""),
        _ => ("other", ""),
    };
    let title = match (kind, subject.lines().next().unwrap_or_default()) {
        (_, "") => call.name.clone(),
        ("execute", command) => command.to_string(),
        (_, subject) => format!("{} {subject}", call.name),
    };
    let mut shown = json!({
        "toolCallId": call.id, "title": title, "name": call.name, "kind": kind, "rawInput": args,
    });
    let path = root.filter(|_| matches!(kind, "read" | "edit") && !subject.is_empty());
    if let Some(path) = path.map(|root| root.join(subject)) {
        shown["locations"] = json!([{ "path": path }]);
        let old = args["old_string"].as_str();
        let new = args["new_string"].as_str().or(args["content"].as_str());
        if let (Some(new), "edit") = (new, kind) {
            shown["content"] =
                json!([{ "type": "diff", "path": path, "oldText": old, "newText": new }]);
        }
    }
    shown
}

fn result(id: &str, name: &str, output: &str) -> Value {
    const LONGEST: usize = 50_000;
    let failed = steps::failed(name, output);
    let mut shown = json!({
        "sessionUpdate": "tool_call_update", "toolCallId": id,
        "status": if failed { "failed" } else { "completed" },
    });
    // A change that worked is best shown by its diff, which is already there.
    if failed || !matches!(name, "Edit" | "Write") {
        let text = match steps::shell_output(output) {
            Some((_, text)) => text,
            None => steps::shown_output(output).to_string(),
        };
        let mut cut: String = text.chars().take(LONGEST).collect();
        if cut.len() < text.len() {
            cut.push_str("\n…");
        }
        shown["content"] =
            json!([{ "type": "content", "content": { "type": "text", "text": cut } }]);
    }
    shown
}

/// The step an approval is about. True when no such step is known, and one is
/// made up from the question itself.
pub fn approval_call(question: &str, steps: &[Message], root: Option<&Path>) -> (Value, bool) {
    let answered = |id: &str| steps.iter().any(|m| m.tool_call_id.as_deref() == Some(id));
    let about = |call: &&ToolCall| {
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
        let subject = ["command", "path", "url", "query"];
        let subject = subject.iter().find_map(|key| args[*key].as_str());
        subject.is_some_and(|subject| !subject.is_empty() && question.contains(subject))
    };
    let calls = steps.iter().rev().flat_map(|m| &m.tool_calls);
    let call = calls.filter(|call| !answered(&call.id)).find(about);
    let (title, body) = steps::describe_approval(question);
    if let Some(call) = call {
        let mut shown = describe(call, root);
        if let Some(change) = root.and_then(|root| whole_change(call, root)) {
            shown["content"] = json!([change]);
            // The new text is the entire file, so it can be written as it is.
            shown["_meta"] = json!({ "harxes": { "whole": true } });
        } else if shown["content"].is_null() && !body.is_empty() {
            // All of what the user agrees to, such as the cost.
            shown["content"] =
                json!([{ "type": "content", "content": { "type": "text", "text": body } }]);
        }
        if shown["kind"] == "other" {
            shown["title"] = title.into();
        }
        return (shown, false);
    }
    let shown = json!({
        "title": title, "kind": "other", "status": "pending",
        "content": [{ "type": "content", "content": { "type": "text", "text": body } }],
    });
    (shown, true)
}

/// The file before and after an edit, so that it can be reviewed in place.
/// None when that cannot be told for sure; the edit itself is shown then.
fn whole_change(call: &ToolCall, root: &Path) -> Option<Value> {
    const LARGEST: u64 = 2_000_000;
    let args: Value = serde_json::from_str(&call.arguments).ok()?;
    let path = root.join(args["path"].as_str()?);
    let known = std::fs::metadata(&path).ok();
    if known.as_ref().is_some_and(|file| file.len() > LARGEST) {
        return None;
    }
    let old = match known {
        Some(_) => Some(std::fs::read_to_string(&path).ok()?),
        None => None,
    };
    let new = match call.name.as_str() {
        "Write" => args["content"].as_str()?.to_string(),
        "Edit" => {
            let (from, to) = (args["old_string"].as_str()?, args["new_string"].as_str()?);
            let old = old.as_deref()?;
            if from.is_empty() || old.matches(from).count() != 1 {
                return None;
            }
            old.replacen(from, to, 1)
        }
        _ => return None,
    };
    Some(json!({ "type": "diff", "path": path, "oldText": old, "newText": new }))
}

/// The path of a `file:` address, short when it is in the project, and the
/// lines named after `#`.
pub fn local_path(uri: &str, root: &Path) -> Option<(String, Option<String>)> {
    let (path, lines) = match uri.strip_prefix("file://")?.split_once('#') {
        Some((path, part)) => (path, Some(part)),
        None => (uri.strip_prefix("file://")?, None),
    };
    let path = decoded(path);
    let path = Path::new(&path);
    let short = path.strip_prefix(root).unwrap_or(path);
    let lines = lines.map(|part| format!("lines {}", part.replace('L', "")));
    Some((short.display().to_string(), lines))
}

/// Undo percent-encoding.
fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten();
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `2026-12-25T10:20:30Z`.
pub fn iso_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Counting years from March puts the leap day last.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn call(id: &str, name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.to_string(),
        }
    }

    fn kinds(news: &[Value]) -> Vec<&str> {
        news.iter()
            .map(|value| value["sessionUpdate"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn a_turn_is_told_once_and_in_order() {
        let root = Path::new("/w");
        let mut sent = Sent::new(7);
        let mut live = LiveTurn::default();
        live.text.push_str("Loo");
        assert_eq!(sent.news(&live, None)[0]["content"]["text"], "Loo");
        assert!(sent.news(&live, None).is_empty());

        // The rest of the text comes with the finished step.
        let mut step =
            Message::assistant_with_tools(vec![call("a", "Read", json!({"path": "x.rs"}))]);
        step.content = "Looking.".into();
        live.push(&step);
        let news = sent.news(&live, Some(root));
        assert_eq!(kinds(&news), ["agent_message_chunk", "tool_call"]);
        assert_eq!(news[0]["content"]["text"], "king.");
        assert_eq!(news[1]["locations"][0]["path"], "/w/x.rs");

        live.push(&Message::tool_result("a", "fn main"));
        live.text.push_str("Do");
        let news = sent.news(&live, None);
        assert_eq!(kinds(&news), ["tool_call_update", "agent_message_chunk"]);
        assert_eq!(news[0]["status"], "completed");
        assert_ne!(news[1]["messageId"], "7-0");
        let last = Message::new(Role::Assistant, "Done");
        assert_eq!(sent.rest(Some(&last)).unwrap()["content"]["text"], "ne");
        assert!(sent.rest(Some(&last)).is_none());
        assert!(sent.interrupted().is_empty());
    }

    #[test]
    fn an_answer_already_told_as_a_step_is_not_repeated() {
        let mut sent = Sent::new(1);
        let mut live = LiveTurn::default();
        let last = Message::new(Role::Assistant, "Done");
        live.push(&last);
        assert_eq!(sent.news(&live, None).len(), 1);
        assert!(sent.rest(Some(&last)).is_none());
        // Nothing was streamed at all: the whole answer is still to come.
        assert!(Sent::new(2).rest(Some(&last)).is_some());
    }

    #[test]
    fn unfinished_steps_end_and_checklists_become_plans() {
        let items = json!({"items": [{"text": "Test", "status": "in_progress"}]});
        let calls = vec![
            call("t", "Todo", items),
            call("b", "Bash", json!({"command": "ls\npwd"})),
        ];
        let transcript = [
            Message::new(Role::System, "secret"),
            Message::new(
                Role::User,
                format!("hi{}", workflow::attachment("file: a", "x")),
            ),
            Message::assistant_with_tools(calls),
        ];
        let news = replay(&transcript, None);
        assert_eq!(
            kinds(&news),
            [
                "user_message_chunk",
                "plan",
                "tool_call",
                "tool_call_update"
            ]
        );
        assert_eq!(news[0]["content"]["text"], "hi");
        assert_eq!(news[1]["entries"][0]["content"], "Test");
        assert_eq!(news[2]["title"], "ls");
        assert_eq!(news[3]["status"], "failed");
    }

    #[test]
    fn an_edit_is_reviewed_as_a_whole_file() {
        let root = std::env::temp_dir().join(format!("hx-acp-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "one\ntwo\none two\n").unwrap();
        let edit = |old: &str| {
            let args = json!({"path": "a.txt", "old_string": old, "new_string": "2"});
            Message::assistant_with_tools(vec![call("e", "Edit", args)])
        };
        let question = "Review proposed edit of a.txt:\n-two\n+2";
        let (shown, alone) = approval_call(question, &[edit("\ntwo")], Some(&root));
        assert!(!alone);
        assert_eq!(shown["toolCallId"], "e");
        assert_eq!(shown["content"][0]["oldText"], "one\ntwo\none two\n");
        assert_eq!(shown["content"][0]["newText"], "one2\none two\n");
        // Which "two" is meant is not clear, so only the edit is shown.
        let (shown, _) = approval_call(question, &[edit("two")], Some(&root));
        assert_eq!(shown["content"][0]["oldText"], "two");
        // A step that already has its result is not the one being asked about.
        let done = [edit("\ntwo"), Message::tool_result("e", "ok")];
        let (shown, alone) = approval_call(question, &done, Some(&root));
        assert!(alone);
        assert_eq!(shown["title"], "Edit a.txt?");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn addresses_and_times_are_readable() {
        let root = Path::new("/w/my app");
        assert_eq!(
            local_path("file:///w/my%20app/src/a.rs#L3-9", root),
            Some(("src/a.rs".into(), Some("lines 3-9".into())))
        );
        assert_eq!(local_path("https://x.dev", root), None);
        assert_eq!(decoded("100%"), "100%");
        let time = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(iso_time(time), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn a_question_shows_all_that_is_agreed_to() {
        let mut step = Message::new(
            harxes_core_domain::domain::value_objects::Role::Assistant,
            "",
        );
        step.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "GenerateImage".into(),
            arguments: r#"{"path":"a.png","prompt":"a cat"}"#.into(),
        });
        let question = "make an image: Paid.\nSaves to a.png\n\na cat";
        let (shown, alone) = approval_call(question, &[step], None);
        assert!(!alone);
        assert_eq!(shown["title"], "Make this image?");
        let text = &shown["content"][0]["content"]["text"];
        assert_eq!(text, "Paid.\nSaves to a.png\n\na cat");
    }
}
