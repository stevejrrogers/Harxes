//! Long-context management: estimates token usage of a transcript and trims
//! older turns when the window budget is exceeded. Pure logic, easily tested.

use super::message::{Message, Role};

/// Rough token estimate (~4 chars per token), good enough for budgeting.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() / 4).max(1) as u64
}

/// Estimated tokens for a whole message.
pub fn message_tokens(m: &Message) -> u64 {
    const IMAGE_TOKENS: u64 = 1_600;
    let mut n = estimate_tokens(&m.content) + m.images.len() as u64 * IMAGE_TOKENS;
    n += m.reasoning.as_deref().map_or(0, estimate_tokens);
    for tc in &m.tool_calls {
        n += estimate_tokens(&tc.name) + estimate_tokens(&tc.arguments);
    }
    if let Some(id) = &m.tool_call_id {
        n += estimate_tokens(id);
    }
    n
}

/// Estimated tokens for a full transcript.
pub fn transcript_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(message_tokens).sum()
}

/// Shorten old tool results once a transcript is long: the model has already
/// used them, and every step sends them again. Only the view sent to the model
/// changes. Results are shortened in groups, so the start of the transcript
/// stays the same between steps and prompt caches keep working.
pub fn shorten_old_results(messages: &mut [Message]) {
    const LONG: u64 = 40_000;
    const KEEP: usize = 8;
    const GROUP: usize = 8;
    const MIN_CHARS: usize = 600;
    const HEAD_CHARS: usize = 200;
    if transcript_tokens(messages) <= LONG {
        return;
    }
    let results = messages.iter().filter(|m| m.role == Role::Tool).count();
    let old = results.saturating_sub(KEEP) / GROUP * GROUP;
    for message in messages
        .iter_mut()
        .filter(|m| m.role == Role::Tool)
        .take(old)
    {
        if message.content.chars().nth(MIN_CHARS).is_none() && message.images.is_empty() {
            continue;
        }
        message.images.clear();
        let head: String = message.content.chars().take(HEAD_CHARS).collect();
        message.content =
            format!("{head}\n[older output removed to save space; run the tool again if needed]");
    }
}

/// Trim a transcript to fit within `max_tokens`. Leading System messages are
/// always kept; newest messages preserved, oldest interior turns dropped first.
pub fn trim_to_budget(messages: Vec<Message>, max_tokens: u64) -> Vec<Message> {
    if transcript_tokens(&messages) <= max_tokens {
        return messages;
    }
    let mut split_at = 0usize;
    while split_at < messages.len() && messages[split_at].role == Role::System {
        split_at += 1;
    }
    let system = &messages[..split_at];
    let rest = &messages[split_at..];

    let mut kept_rev: Vec<Message> = Vec::new();
    for m in rest.iter().rev() {
        kept_rev.push(m.clone());
        let total: u64 = transcript_tokens(system) + transcript_tokens(&kept_rev);
        if total > max_tokens {
            kept_rev.pop();
            break;
        }
    }

    // Never cut between an assistant tool_calls message and its tool results:
    // an orphaned Role::Tool result is rejected by providers. Drop leading
    // (oldest) tool results until the window starts at a clean boundary.
    while let Some(last) = kept_rev.last() {
        if last.role == Role::Tool {
            kept_rev.pop();
        } else {
            break;
        }
    }

    // Never drop the newest message (the live user prompt): if it alone blows
    // the budget, send it anyway — an over-long call beats a silent no-op.
    if kept_rev.is_empty() {
        if let Some(newest) = rest.last() {
            kept_rev.push(newest.clone());
        }
    }

    let mut out = system.to_vec();
    out.extend(kept_rev.into_iter().rev());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_old_long_results_are_shortened() {
        let result = |n: usize| Message::tool_result(n.to_string(), "é".repeat(20_000));
        let mut few: Vec<Message> = (0..15).map(result).collect();
        let before = few.clone();
        shorten_old_results(&mut few);
        assert!(few.iter().zip(&before).all(|(a, b)| a.content == b.content));

        let shortened = |count: usize| {
            let mut all: Vec<Message> = (0..count).map(result).collect();
            all.insert(0, Message::tool_result("short", "ok"));
            shorten_old_results(&mut all);
            assert_eq!(all[0].content, "ok");
            all.iter().filter(|m| m.content.contains("removed")).count()
        };
        // The same results stay shortened until a whole group is due.
        assert_eq!(shortened(16), 7);
        assert_eq!(shortened(22), 7);
        assert_eq!(shortened(23), 15);
    }

    #[test]
    fn fits_within_budget_returns_unchanged() {
        let msgs = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, "hello world"),
        ];
        let out = trim_to_budget(msgs.clone(), 1000);
        assert_eq!(out.len(), msgs.len());
    }

    #[test]
    fn never_strands_tool_results_at_the_window_edge() {
        use super::super::tool_call::ToolCall;
        let big = "x".repeat(2000);
        let mut call_msg = Message::assistant_with_tools(vec![ToolCall {
            id: "c1".into(),
            name: "Bash".into(),
            arguments: big,
        }]);
        call_msg.content = String::new();
        let msgs = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, "do it"),
            call_msg,
            Message::tool_result("c1".to_string(), "out".to_string()),
            Message::new(Role::Assistant, "done"),
            Message::new(Role::User, "next"),
        ];
        // Budget small enough to cut inside the tool exchange.
        let out = trim_to_budget(msgs, 30);
        // Window must not START with an orphaned tool result.
        let first_non_system = out.iter().find(|m| m.role != Role::System).unwrap();
        assert_ne!(first_non_system.role, Role::Tool, "{out:?}");
        // The live user prompt survives.
        assert_eq!(out.last().unwrap().content, "next");
    }

    #[test]
    fn oversized_newest_message_is_still_sent() {
        let huge = "y".repeat(10_000);
        let msgs = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, huge.clone()),
        ];
        let out = trim_to_budget(msgs, 50);
        assert_eq!(out.last().unwrap().content, huge);
    }

    #[test]
    fn trims_oldest_turns_first() {
        // Each user message ~ large so budget forces dropping oldest.
        let big = "x".repeat(400);
        let msgs = vec![
            Message::new(Role::System, "sys"),
            Message::new(Role::User, big.clone()),
            Message::new(Role::Assistant, "ok1"),
            Message::new(Role::User, big.clone()),
            Message::new(Role::Assistant, "ok2"),
        ];
        // budget ~ enough for system + last ~2 turns but not all
        let out = trim_to_budget(msgs.clone(), 320);
        assert!(transcript_tokens(&out) <= 320);
        // newest assistant still present
        assert!(out.iter().any(|m| m.content == "ok2"));
        // system preserved first
        assert_eq!(out[0].role, Role::System);
    }
}
