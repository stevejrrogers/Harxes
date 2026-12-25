//! Conversation messages drawn as terminal lines.

use std::sync::OnceLock;

use harxes_core_domain::domain::services::tool_protocol::{parse_todo, TodoItem, TodoStatus};
use harxes_core_domain::domain::value_objects::{Message, Role, ToolCall};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub use crate::md::wrap;
use crate::{md, steps, workflow};

/// Colours beyond the terminal's own. Text keeps the terminal's foreground.
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub accent: Color,
    pub dim: Color,
    pub user_bg: Color,
    pub added_bg: Color,
    pub removed_bg: Color,
    pub ok: Color,
    pub err: Color,
    pub warn: Color,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let pick = |on_dark: (u8, u8, u8), on_light: (u8, u8, u8)| {
            let (r, g, b) = if dark { on_dark } else { on_light };
            Color::Rgb(r, g, b)
        };
        Self {
            dark,
            accent: pick((217, 119, 87), (189, 93, 58)),
            dim: pick((140, 140, 136), (115, 114, 108)),
            user_bg: pick((55, 55, 53), (236, 234, 226)),
            added_bg: pick((32, 58, 38), (218, 244, 222)),
            removed_bg: pick((74, 34, 36), (253, 224, 222)),
            ok: pick((110, 175, 120), (44, 122, 57)),
            err: pick((235, 110, 105), (185, 45, 45)),
            warn: pick((220, 170, 80), (150, 100, 10)),
        }
    }

    pub fn dim(self) -> Style {
        Style::new().fg(self.dim)
    }
}

/// How the conversation should be drawn.
#[derive(Clone, Copy)]
pub struct View {
    pub width: usize,
    /// Show whole tool outputs instead of the first lines.
    pub detail: bool,
    pub palette: Palette,
}

/// Text safe to put in terminal cells: no escape sequences, no tabs.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // Parameters run until a letter or another final byte.
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Cut `text` to `width` cells, marking the cut.
pub fn elide(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 1;
    for c in text.chars() {
        used += c.width().unwrap_or(0);
        if used > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// Columns to indent wrapped rows by, so list text lines up.
fn hanging(line: &Line) -> usize {
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let body = text.trim_start_matches(' ');
    let lead = text.len() - body.len();
    if body.starts_with("• ") {
        return lead + 2;
    }
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && body[digits..].starts_with(". ") {
        return lead + digits + 2;
    }
    lead
}

/// Put `lines` under a marker: `first` before the first row, spaces after.
fn under(
    lines: impl IntoIterator<Item = Line<'static>>,
    first: Span<'static>,
    width: usize,
) -> Vec<Line<'static>> {
    let lead = first.width();
    let mut first = Some(first);
    let mut out = Vec::new();
    for line in lines {
        let indent = hanging(&line);
        for mut row in wrap(line, width.saturating_sub(lead).max(8), indent) {
            let lead = first.take().unwrap_or_else(|| Span::raw(" ".repeat(lead)));
            row.spans.insert(0, lead);
            out.push(row);
        }
    }
    out
}

/// Every message in order. The result of a call is drawn with the call.
pub fn messages(messages: &[Message], view: View, live: bool) -> Vec<Vec<Line<'static>>> {
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| one(message, &messages[index..], view, live))
        .collect()
}

fn one(message: &Message, later: &[Message], view: View, live: bool) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    match message.role {
        Role::User => {
            out.push(Line::default());
            out.extend(user(workflow::typed_text(&message.content), view));
        }
        Role::Assistant => {
            if !message.content.trim().is_empty() {
                out.extend(reply(&message.content, view));
            }
            for call in &message.tool_calls {
                if call.name == "Todo" && (live || steps::replaced(call, later)) {
                    continue;
                }
                let output = later
                    .iter()
                    .find(|m| m.tool_call_id.as_deref() == Some(call.id.as_str()))
                    .map(|m| m.content.as_str());
                out.push(Line::default());
                out.extend(tool(call, output, view));
            }
        }
        Role::Tool | Role::System => {}
    }
    out
}

fn user(text: &str, view: View) -> Vec<Line<'static>> {
    let style = Style::new().bg(view.palette.user_bg);
    let lines = clean(text)
        .lines()
        .map(|line| Line::raw(line.to_string()))
        .collect::<Vec<_>>();
    let marker = Span::styled("❯ ", Style::new().fg(view.palette.dim));
    let mut rows = under(lines, marker, view.width.saturating_sub(1));
    for row in &mut rows {
        let pad = view.width.saturating_sub(row.width());
        row.spans.push(Span::raw(" ".repeat(pad)));
        row.style = style;
    }
    rows
}

pub fn reply(text: &str, view: View) -> Vec<Line<'static>> {
    let dark = view.palette.dark;
    let body = clean(text);
    let lines = md::md_lines(
        body.trim(),
        view.width.saturating_sub(2),
        &|language, code| highlight(language, code, dark),
    );
    let mut out = vec![Line::default()];
    out.extend(under(lines, Span::raw("⏺ "), view.width));
    out
}

/// Name and subject of a call, as in `Read(src/main.rs)`.
fn describe(call: &ToolCall) -> (String, String) {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let subject = ["command", "path", "query", "description", "url", "pattern"]
        .iter()
        .find_map(|key| args.get(key).and_then(|value| value.as_str()))
        .map(clean)
        .unwrap_or_default();
    let name = match call.name.as_str() {
        "Edit" => "Update",
        "Todo" => "Checklist",
        name => name,
    };
    (name.to_string(), subject.replace('\n', " "))
}

fn tool(call: &ToolCall, output: Option<&str>, view: View) -> Vec<Line<'static>> {
    let palette = view.palette;
    let (name, subject) = describe(call);
    let failed = output.is_some_and(|output| steps::failed(&call.name, output));
    let mark = match output {
        None => palette.warn,
        Some(output) if steps::cancelled(output).is_some() => palette.dim,
        Some(_) if failed => palette.err,
        Some(_) => palette.ok,
    };
    let room = view.width.saturating_sub(name.width() + 5);
    let mut header = vec![Span::styled(
        name,
        Style::new().add_modifier(Modifier::BOLD),
    )];
    if !subject.is_empty() {
        let subject = if view.detail {
            subject
        } else {
            elide(&subject, room)
        };
        header.push(Span::raw(format!("({subject})")));
    }
    let mut out = under(
        [Line::from(header)],
        Span::styled("⏺ ", Style::new().fg(mark)),
        view.width,
    );
    let body = tool_body(call, output, failed, view);
    out.extend(under(
        body,
        Span::styled("  ⎿  ", palette.dim()),
        view.width,
    ));
    out
}

fn tool_body(
    call: &ToolCall,
    output: Option<&str>,
    failed: bool,
    view: View,
) -> Vec<Line<'static>> {
    let palette = view.palette;
    let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let arg = |key: &str| args.get(key).and_then(|value| value.as_str());
    let note = |text: String| Line::styled(text, palette.dim());
    if call.name == "Todo" {
        return checklist(&parse_todo(&call.arguments).unwrap_or_default(), palette);
    }
    let Some(output) = output else {
        return vec![note("Running…".into())];
    };
    let output = steps::shown_output(output);
    match call.name.as_str() {
        "Edit" if !failed => {
            let diff = steps::edit_diff(&call.arguments);
            let count = |sign: char| diff.lines().filter(|line| line.starts_with(sign)).count();
            let mut out = vec![note(format!("+{} −{}", count('+'), count('-')))];
            out.extend(diff_lines(&diff, view, 24));
            out
        }
        "Write" if !failed => {
            let content = arg("content").unwrap_or_default();
            let mut out = vec![note(format!("Wrote {} lines", content.lines().count()))];
            out.extend(head(&clean(content), 6, view));
            out
        }
        "Read" if !failed && !view.detail => {
            // A hook's complaint about the file is not part of the file.
            let (text, hook) = match output.split_once("\n[post-tool hook failed: ") {
                Some((text, hook)) => (text, Some(hook.trim_end_matches(']'))),
                None => (output, None),
            };
            let mut out = vec![note(if text == "[image attached]" {
                "Looked at the image".into()
            } else {
                format!("Read {} lines", text.lines().count())
            })];
            out.extend(hook.map(|hook| note(format!("Hook: {}", clean(hook)))));
            out
        }
        "Search" if !failed && !view.detail => {
            vec![note(format!("Found {} lines", output.lines().count()))]
        }
        _ => {
            let (code, text) = match steps::shell_output(output) {
                Some((code, text)) => (code, text),
                None => (0, output.to_string()),
            };
            let text = clean(text.trim_matches('\n'));
            let mut out = Vec::new();
            if code != 0 {
                out.push(Line::styled(
                    format!("Exit code {code}"),
                    Style::new().fg(palette.err),
                ));
            }
            if text.trim().is_empty() && code == 0 {
                out.push(note("(no output)".into()));
            } else if failed {
                // Errors are usually explained at the end.
                out.extend(tail(&text, 10, view));
            } else {
                out.extend(head(&text, 4, view));
            }
            out
        }
    }
}

/// Most lines shown for one output, however long it is.
const MAX_DETAIL: usize = 500;

fn head(text: &str, limit: usize, view: View) -> Vec<Line<'static>> {
    let total = text.lines().count();
    let limit = if view.detail { MAX_DETAIL } else { limit };
    // Naming one or two hidden lines takes as much room as showing them.
    let limit = if total <= limit + 2 { total } else { limit };
    let mut out: Vec<Line> = text
        .lines()
        .take(limit)
        .map(|line| Line::styled(line.to_string(), view.palette.dim()))
        .collect();
    if total > limit {
        out.push(more(total - limit, view));
    }
    out
}

fn tail(text: &str, limit: usize, view: View) -> Vec<Line<'static>> {
    let total = text.lines().count();
    let limit = if view.detail { MAX_DETAIL } else { limit };
    let hidden = total.saturating_sub(limit);
    let mut out = Vec::new();
    if hidden > 0 {
        out.push(more(hidden, view));
    }
    out.extend(
        text.lines()
            .skip(hidden)
            .map(|line| Line::styled(line.to_string(), view.palette.dim())),
    );
    out
}

fn more(hidden: usize, view: View) -> Line<'static> {
    let hint = if view.detail {
        ""
    } else {
        " (ctrl+o to expand)"
    };
    Line::styled(format!("… {hidden} more lines{hint}"), view.palette.dim())
}

/// A unified diff with coloured rows.
pub fn diff_lines(diff: &str, view: View, limit: usize) -> Vec<Line<'static>> {
    let palette = view.palette;
    let limit = if view.detail {
        limit.max(MAX_DETAIL)
    } else {
        limit
    };
    let total = diff.lines().count();
    let mut out: Vec<Line> = diff
        .lines()
        .take(limit)
        .map(|line| {
            let style = if line.starts_with("+++") || line.starts_with("---") {
                palette.dim()
            } else if line.starts_with('+') {
                Style::new().bg(palette.added_bg)
            } else if line.starts_with('-') {
                Style::new().bg(palette.removed_bg)
            } else if line.starts_with("@@") {
                Style::new().fg(Color::Cyan)
            } else {
                Style::new()
            };
            Line::from(Span::styled(clean(line), style))
        })
        .collect();
    if total > limit {
        out.push(more(total - limit, view));
    }
    out
}

pub fn checklist(items: &[TodoItem], palette: Palette) -> Vec<Line<'static>> {
    items
        .iter()
        .map(|item| {
            let (mark, ink, style) = match item.status {
                TodoStatus::Completed => (
                    "✔ ",
                    palette.ok,
                    palette.dim().add_modifier(Modifier::CROSSED_OUT),
                ),
                TodoStatus::InProgress => (
                    "◼ ",
                    palette.accent,
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                TodoStatus::Pending => ("◻ ", palette.dim, Style::new()),
            };
            Line::from(vec![
                Span::styled(mark, Style::new().fg(ink)),
                Span::styled(clean(&item.text).replace('\n', " "), style),
            ])
        })
        .collect()
}

fn highlight(language: &str, code: &str, dark: bool) -> Vec<Line<'static>> {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let syntaxes = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let themes = THEMES.get_or_init(ThemeSet::load_defaults);
    let theme = &themes.themes[if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    }];
    let syntax = syntaxes
        .find_syntax_by_token(language)
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
    // One highlighter for the whole block, so strings and comments that span
    // lines keep their colour.
    let mut highlighter = HighlightLines::new(syntax, theme);
    code.split('\n')
        .map(|line| {
            let source = format!("{line}\n");
            let spans = highlighter
                .highlight_line(&source, syntaxes)
                .unwrap_or_default()
                .into_iter()
                .map(|(style, text)| {
                    let ink = style.foreground;
                    Span::styled(
                        text.trim_end_matches('\n').to_string(),
                        Style::new().fg(Color::Rgb(ink.r, ink.g, ink.b)),
                    )
                });
            Line::from_iter(std::iter::once(Span::raw("  ")).chain(spans))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(width: usize) -> View {
        View {
            width,
            detail: false,
            palette: Palette::new(true),
        }
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_string())
            .collect()
    }

    #[test]
    fn long_lines_break_at_spaces_and_keep_their_indent() {
        let rows = wrap(Line::raw("• alpha beta gamma"), 12, 2);
        assert_eq!(text(&rows), ["• alpha beta", "  gamma"]);
        let rows = wrap(Line::raw("abcdefghij"), 4, 0);
        assert_eq!(text(&rows), ["abcd", "efgh", "ij"]);
        assert!(wrap(Line::raw("  indented words here"), 9, 2)
            .iter()
            .all(|row| row.width() <= 9));
    }

    #[test]
    fn escape_sequences_never_reach_the_screen() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m\tx\r\n"), "red    x\n");
        assert_eq!(clean("\u{1b}]0;title\u{7}ok"), "ok");
    }

    #[test]
    fn a_call_is_drawn_with_its_output() {
        let call = ToolCall {
            id: "a".into(),
            name: "Bash".into(),
            arguments: r#"{"command":"seq 8"}"#.into(),
        };
        let output = "exit=0 stdout=1\n2\n3\n4\n5\n6\n7\n8\n stderr=";
        let transcript = [
            Message::assistant_with_tools(vec![call]),
            Message::tool_result("a", output),
        ];
        let drawn = messages(&transcript, view(60), false).concat();
        assert_eq!(
            text(&drawn),
            [
                "",
                "⏺ Bash(seq 8)",
                "  ⎿  1",
                "     2",
                "     3",
                "     4",
                "     … 4 more lines (ctrl+o to expand)"
            ]
        );
    }
}
