//! Terminal UI helpers: live tool-feedback observer, ANSI styling, banners,
//! turn dividers and syntax highlighting for code blocks.

use harxes_core_domain::domain::value_objects::{Message, Role};
use harxes_core_domain::ports::ToolObserver;
use std::sync::{Arc, Mutex, OnceLock};

/// ANSI color helper wrapping raw escape codes.
pub struct C;
impl C {
    pub fn bold(s: &str) -> String {
        format!("\x1b[1m{}\x1b[0m", s)
    }
    pub fn cyan(s: &str) -> String {
        format!("\x1b[36m{}\x1b[0m", s)
    }
    pub fn green(s: &str) -> String {
        format!("\x1b[32m{}\x1b[0m", s)
    }
    pub fn yellow(s: &str) -> String {
        format!("\x1b[33m{}\x1b[0m", s)
    }
    pub fn dim(s: &str) -> String {
        format!("\x1b[2m{}\x1b[0m", s)
    }
}

/// Prints live tool feedback lines as tools execute (e.g. "⏺ Bash(cmd)") and
/// mirrors the currently-executing tools into a shared buffer the TUI renders.
pub struct LiveToolObserver {
    pub active: Arc<Mutex<Vec<String>>>,
    pub live: Arc<Mutex<LiveTurn>>,
}

/// The running turn so far. Text and finished steps share one lock so a reader
/// always sees them in the order they happened.
#[derive(Clone, Default)]
pub struct LiveTurn {
    /// Finished steps: assistant messages with tool calls, and tool results.
    pub messages: Vec<Message>,
    /// Text of the assistant message still being written.
    pub text: String,
}

impl LiveTurn {
    pub fn push(&mut self, message: &Message) {
        if message.role == Role::Assistant {
            self.text.clear();
        }
        self.messages.push(message.clone());
    }

    /// Take everything that happened, as a valid transcript tail. Providers
    /// reject a tool call without a result, so unfinished calls get one.
    pub fn take_partial(&mut self) -> Vec<Message> {
        let mut out = std::mem::take(&mut self.messages);
        let answered: Vec<String> = out
            .iter()
            .filter_map(|message| message.tool_call_id.clone())
            .collect();
        // Only the last step can still be running, so appending keeps order.
        let missing: Vec<Message> = out
            .iter()
            .flat_map(|message| &message.tool_calls)
            .filter(|call| !answered.contains(&call.id))
            .map(|call| Message::tool_result(call.id.clone(), "interrupted before it finished"))
            .collect();
        out.extend(missing);
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() {
            out.push(Message::new(Role::Assistant, text));
        }
        out
    }
}

impl ToolObserver for LiveToolObserver {
    fn on_tool_start(&self, name: &str, args_preview: &str) {
        if let Ok(mut a) = self.active.lock() {
            a.push(format!("{name} {args_preview}"));
        }
        if std::env::var("HARXES_TUI").is_ok() {
            return;
        }
        println!(
            "{} {} {}",
            C::cyan("⏺"),
            C::bold(name),
            C::dim(args_preview)
        );
    }
    fn on_message(&self, message: &Message) {
        if let Ok(mut live) = self.live.lock() {
            live.push(message);
        }
    }
    fn on_tool_result(&self, name: &str, _result_preview: &str) {
        if let Ok(mut active) = self.active.lock() {
            let prefix = format!("{name} ");
            if let Some(index) = active.iter().rposition(|entry| entry.starts_with(&prefix)) {
                active.remove(index);
            }
        }
    }
}

fn ctx() -> (
    &'static syntect::parsing::SyntaxSet,
    &'static syntect::highlighting::Theme,
) {
    static SS: OnceLock<syntect::parsing::SyntaxSet> = OnceLock::new();
    static TH: OnceLock<syntect::highlighting::Theme> = OnceLock::new();
    let ss = SS.get_or_init(syntect::parsing::SyntaxSet::load_defaults_newlines);
    let th = TH.get_or_init(|| {
        let ts = syntect::highlighting::ThemeSet::load_defaults();
        ts.themes["base16-ocean.dark"].clone()
    });
    (ss, th)
}

fn hl_line(
    ss: &syntect::parsing::SyntaxSet,
    theme: &syntect::highlighting::Theme,
    syntax: &syntect::parsing::SyntaxReference,
    line: &str,
) -> String {
    use std::fmt::Write as _;
    use syntect::easy::HighlightLines;
    use syntect::highlighting::Style;
    let mut h = HighlightLines::new(syntax, theme);
    let ranges = h.highlight_line(line, ss).unwrap_or_default();
    let mut out = String::new();
    for (st, txt) in ranges {
        if txt.is_empty() {
            continue;
        }
        if st == Style::default() {
            out.push_str(txt);
        } else {
            let fg = st.foreground;
            let _ = write!(out, "\x1b[38;2;{};{};{}m{}\x1b[0m", fg.r, fg.g, fg.b, txt);
        }
    }
    out
}

/// Render model text with fenced ```code``` blocks syntax-highlighted.
pub fn render_assistant(text: &str) -> String {
    if !text.contains("```") {
        return text.to_string();
    }
    let (ss, th) = ctx();
    let mut out = String::new();
    let mut rest = text;
    while let Some(pos) = rest.find("```") {
        out.push_str(&rest[..pos]);
        rest = &rest[pos + 3..];
        // language tag line
        let le = rest.find('\n').unwrap_or(rest.len());
        let lang = rest[..le].trim().to_string();
        rest = if le < rest.len() { &rest[le + 1..] } else { "" };
        match rest.find("```") {
            Some(end) => {
                if !lang.is_empty() {
                    if let Some(syn) = ss.find_syntax_by_token(&lang) {
                        for line in rest[..end].split('\n') {
                            out.push_str(&hl_line(ss, th, syn, line));
                            out.push('\n');
                        }
                    } else {
                        for line in rest[..end].split('\n') {
                            out.push_str(&C::green(line));
                            out.push('\n');
                        }
                    }
                } else {
                    for line in rest[..end].split('\n') {
                        out.push_str(&C::green(line));
                        out.push('\n');
                    }
                }
                rest = &rest[end + 3..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// Toggle TUI mode: when true, suppress stdio tool feedback.
pub fn tui_mode(mode: bool) {
    if mode {
        std::env::set_var("HARXES_TUI", "1");
    } else {
        std::env::remove_var("HARXES_TUI");
    }
}

/// Context window size for a model id (tokens). Conservative defaults.
pub fn context_window(model: &str) -> u64 {
    let m = model.to_lowercase();
    let m = m.replace('.', "-");
    let large = [
        "fable",
        "mythos",
        "opus-5",
        "opus-4-6",
        "opus-4-7",
        "opus-4-8",
        "sonnet-5",
        "sonnet-4-6",
        "haiku-5",
    ];
    if large.iter().any(|name| m.contains(name)) {
        1_000_000
    } else if m.contains("claude") {
        200_000
    } else if ["gpt-6", "gpt-5-4", "gpt-5-5", "gpt-5-6"]
        .iter()
        .any(|name| m.contains(name))
    {
        // They take more, but at up to twice the price per token.
        272_000
    } else if m.contains("gemini") {
        1_000_000
    } else {
        128_000
    }
}
