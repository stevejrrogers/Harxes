//! How steps, checklists and approvals read, for both the terminal and the
//! desktop app.

use harxes_core_domain::domain::services::tool_protocol::{TodoItem, TodoStatus};
use harxes_core_domain::domain::value_objects::{Message, Role, ToolCall};

/// `75` seconds as `1m 15s`.
pub fn elapsed(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        _ => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

/// Whether a newer checklist in the same turn makes this one out of date.
pub fn replaced(call: &ToolCall, later: &[Message]) -> bool {
    later
        .iter()
        .take_while(|message| message.role != Role::User)
        .flat_map(|message| &message.tool_calls)
        .filter(|other| other.name == "Todo")
        .last()
        .is_some_and(|last| last.id != call.id)
}

/// Asked before the agent sees what the user did in the terminal.
pub const TERMINAL_QUESTION: &str = "read the terminal";

/// Heading and body for an approval request. Anything unrecognised is shown
/// verbatim, so no part of what is being approved can go missing.
pub fn describe_approval(description: &str) -> (String, String) {
    if let Some(command) = description
        .strip_prefix("run bash \"")
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return ("Run this command?".into(), command.into());
    }
    if let Some((first, body)) = description.split_once('\n') {
        for (prefix, verb) in [
            ("Review proposed edit of ", "Edit"),
            ("Review proposed write of ", "Write"),
            ("Review proposed change to ", "Change"),
        ] {
            if let Some(path) = first.strip_prefix(prefix) {
                let path = path.trim_end_matches(':');
                // The heading already names the file.
                let header = format!("--- a/{path}\n+++ b/{path}\n");
                let body = body.strip_prefix(header.as_str()).unwrap_or(body);
                return (format!("{verb} {path}?"), body.into());
            }
        }
    }
    if let Some(url) = description.strip_prefix("fetch ") {
        return ("Open this page?".into(), url.into());
    }
    if description == TERMINAL_QUESTION {
        let what = "The latest commands in VS Code's terminal and what they printed.";
        return ("Let the agent read your terminal?".into(), what.into());
    }
    if let Some(wish) = description.strip_prefix("make an image: ") {
        return ("Make this image?".into(), wish.into());
    }
    if let Some(host) = description.strip_prefix("connect to ") {
        return ("Let this command connect?".into(), host.into());
    }
    if let Some(query) = description.strip_prefix("search the web for ") {
        return ("Search the web?".into(), query.into());
    }
    ("Allow this action?".into(), description.into())
}

/// A step's output without the parts meant only for the model.
pub fn shown_output(output: &str) -> &str {
    output
        .strip_prefix(harxes_core_domain::ports::WEB_NOTICE)
        .unwrap_or(output)
}

/// What an "always allow" answer covers, in words.
pub fn allow_subject(key: &str) -> String {
    if let Some(host) = key.strip_prefix("net:") {
        return format!("connections to {host}");
    }
    match key.strip_prefix("web:") {
        Some(site) => format!("pages on {site}"),
        None if key == "GenerateImage" => "making images".into(),
        None if key == "Terminal" => "reading the terminal".into(),
        None if key == "WebSearch" => "web searches".into(),
        None => key.into(),
    }
}

/// Why the model is being waited for, when a request failed and is retried.
pub fn retry_note(active: &[String]) -> Option<String> {
    let note = active.iter().find_map(|tool| tool.strip_prefix("retry "))?;
    let mut letters = note.chars();
    let first = letters.next()?;
    Some(first.to_uppercase().chain(letters).collect())
}

/// How far along a checklist is.
#[allow(dead_code)] // Only the desktop app shows a count.
pub fn progress(items: &[TodoItem]) -> String {
    let done = items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    format!("{done} of {} done", items.len())
}

/// What an `Edit` call changed, as diff rows.
pub fn edit_diff(arguments: &str) -> String {
    let args: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let text = |key: &str| args.get(key).and_then(|value| value.as_str()).unwrap_or("");
    let old: Vec<&str> = text("old_string").lines().collect();
    let new: Vec<&str> = text("new_string").lines().collect();
    harxes_app::services::file_edit::line_diff(&old, &new)
        .into_iter()
        .map(|(sign, line)| format!("{sign}{line}\n"))
        .collect()
}

/// Exit code and readable text from a shell result such as
/// `exit=1 stdout=... stderr=...`.
pub fn shell_output(raw: &str) -> Option<(i32, String)> {
    let (code, rest) = raw.strip_prefix("exit=")?.split_once(" stdout=")?;
    let (stdout, stderr) = rest.rsplit_once(" stderr=")?;
    let text = [stdout, stderr]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Some((code.parse().ok()?, text))
}

/// What to call a step the user kept from finishing. Not an error.
pub fn cancelled(output: &str) -> Option<&'static str> {
    if output.starts_with("permission denied") {
        Some("denied")
    } else if output.starts_with("interrupted before") {
        Some("stopped")
    } else {
        None
    }
}

pub fn failed(name: &str, output: &str) -> bool {
    cancelled(output).is_some()
        || output.starts_with("tool error")
        || output.starts_with(&format!("{} error", name.to_lowercase()))
        || shell_output(output).is_some_and(|(code, _)| code != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_shows_every_changed_line() {
        let diff = "Review proposed edit of a.rs:\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n--- x\n+y";
        assert_eq!(
            describe_approval(diff),
            ("Edit a.rs?".into(), "@@ -1 +1 @@\n--- x\n+y".into())
        );
        assert_eq!(
            describe_approval("run bash \"echo \"hi\"\"").1,
            "echo \"hi\""
        );
        assert_eq!(describe_approval("mcp thing\nz").1, "mcp thing\nz");
        assert_eq!(
            describe_approval("fetch https://docs.rs/"),
            ("Open this page?".into(), "https://docs.rs/".into())
        );
        assert_eq!(allow_subject("web:docs.rs"), "pages on docs.rs");
        assert_eq!(allow_subject("cargo"), "cargo");
        let active = ["Read a".to_string(), "retry rate limited".to_string()];
        assert_eq!(retry_note(&active).as_deref(), Some("Rate limited"));
        assert_eq!(retry_note(&active[..1]), None);
        let page = format!("{}Hi", harxes_core_domain::ports::WEB_NOTICE);
        assert_eq!(shown_output(&page), "Hi");
    }

    #[test]
    fn only_the_latest_checklist_of_a_turn_is_kept() {
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "Todo".into(),
            arguments: "{}".into(),
        };
        let turn = |id: &str| Message::assistant_with_tools(vec![call(id)]);
        let messages = [
            turn("a"),
            turn("b"),
            Message::new(Role::User, "hi"),
            turn("c"),
        ];
        assert!(replaced(&call("a"), &messages));
        assert!(!replaced(&call("b"), &messages[1..]));
        assert!(!replaced(&call("c"), &messages[3..]));
    }

    #[test]
    fn shell_results_are_unpacked() {
        assert_eq!(
            shell_output("exit=1 stdout=a\nb stderr=oops"),
            Some((1, "a\nb\noops".into()))
        );
        assert_eq!(shell_output("plain text"), None);
        assert!(failed("Bash", "exit=1 stdout= stderr=x"));
        assert!(!failed("Bash", "exit=0 stdout= stderr="));
        assert!(failed("Edit", "edit error: no match"));
        let denied = "permission denied: 'ls' was not approved";
        assert!(failed("Bash", denied));
        assert_eq!(cancelled(denied), Some("denied"));
        assert_eq!(cancelled("exit=1 stdout= stderr=x"), None);
    }
}
