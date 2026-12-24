//! Full-screen TUI (ratatui) - opencode-style layout.
//! Title bar, scrollable chat pane with avatars and syntax highlighting,
//! a right-side status panel, and a separate input box at the bottom.

use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};
use std::sync::OnceLock;
use std::time::Duration;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as SynColor, FontStyle as SynFont};
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// Light/dark theme controlling pane backgrounds.
#[derive(Debug, Clone, Copy)]
pub struct PaneTheme {
    pub bg_status: Color,
    pub bg_input: Color,
}

impl PaneTheme {
    pub fn dark() -> Self {
        Self {
            bg_status: Color::Indexed(234),
            bg_input: Color::Indexed(236),
        }
    }
    pub fn light() -> Self {
        Self {
            bg_status: Color::White,
            bg_input: Color::Indexed(254),
        }
    }
}

/// A checklist item the agent breaks its task down into.
#[derive(Debug, Clone)]
pub struct TaskItem {
    pub label: String,
    pub done: bool,
}

impl TaskItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            done: false,
        }
    }
}

#[derive(Clone)]
/// Step-through state for `harxes --replay <id>`.
pub struct ReplayState {
    /// Chat lines grouped per step (one step ≈ one transcript message).
    pub steps: Vec<Vec<ChatLine>>,
    /// How many steps are currently shown.
    pub pos: usize,
    /// Set when the user chose to fork at the current position.
    pub fork_at: Option<usize>,
}

impl ReplayState {
    /// Rebuild `lines` to show the first `pos` steps.
    pub fn visible_lines(&self) -> Vec<ChatLine> {
        self.steps[..self.pos.min(self.steps.len())]
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
pub enum ChatLine {
    User(String),
    Agent(String),
    Tool(String),
    /// A tool call with its output: collapsed to `summary` by default,
    /// Ctrl+O reveals `body`.
    ToolBlock { summary: String, body: Vec<String> },
}

pub struct StatusInfo {
    pub provider: String,
    pub model: String,
    pub total_tokens: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// Input tokens of the most recent turn — proxy for current context size.
    pub last_input_tokens: u64,
    /// Session cost cap (USD), when the user set one with /budget.
    pub budget_usd: Option<f64>,
    pub tools_used: Vec<String>,
    pub total_cost: f64,
    pub cwd: String,
    pub git_branch: Option<String>,
}

/// Short label for the current working directory (last 2 segments).
fn current_dir_label() -> String {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let shown = if !home.is_empty() && cwd.starts_with(&home) {
        format!("~{}", &cwd[home.len()..])
    } else {
        cwd
    };
    shown
}

/// Detect the current git branch by walking up from the CWD looking for
/// `.git/HEAD` (no subprocess).
fn current_git_branch() -> Option<String> {
    use std::fs;
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let head = fs::read_to_string(dir.join(".git").join("HEAD"));
        if let Ok(content) = head {
            if let Some(branch) = content.strip_prefix("ref: refs/heads/") {
                return Some(branch.trim().to_string());
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

pub struct AppState {
    pub lines: Vec<ChatLine>,
    pub input: String,
    pub processing: bool,
    pub scroll: u16,
    pub status: StatusInfo,
    pub history: Vec<String>,
    pub hist_pos: Option<usize>,
    pub auto_scroll: bool,
    pub spinner: u32,
    pub typing_text: String,
    pub typing_shown: usize,
    /// Custom slash commands loaded from .harxes/commands/*.md ("/name ").
    pub extra_commands: Vec<String>,
    /// Slash command autocomplete menu state.
    pub completions: Vec<String>,
    pub completion_sel: usize,
    /// Live view of tools currently executing (shared with the background task).
    pub active_tools: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// Outstanding approval request awaiting a y/n answer (if any).
    pub approval_prompt: Option<String>,
    /// Key answer to the pending approval, consumed by the REPL poll loop:
    /// 'y' once, 'n' deny, 's' session, 'w' always (persist).
    pub approval_choice: Option<char>,
    /// Esc was pressed while a turn was running: the REPL aborts the turn.
    pub cancel_requested: bool,
    /// Ctrl+O: show tool output bodies instead of collapsed summaries.
    pub show_tool_detail: bool,
    /// Replay mode: step through a saved session instead of chatting.
    pub replay: Option<ReplayState>,
    /// Workspace file list for the @file picker (lazy, cached).
    pub workspace_files: Option<std::rc::Rc<Vec<String>>>,
    /// Agent-proposed plan broken into subtasks with checkboxes.
    pub plan: Vec<TaskItem>,
    /// Pane background theme (dark or light).
    pub theme: PaneTheme,
}

impl AppState {
    pub fn new(provider: &str, model: &str) -> Self {
        Self {
            lines: vec![],
            input: String::new(),
            processing: false,
            scroll: 0,
            status: StatusInfo {
                provider: provider.to_string(),
                model: model.to_string(),
                total_tokens: 0,
                total_input_tokens: 0,
                total_output_tokens: 0,
                last_input_tokens: 0,
                budget_usd: None,
                tools_used: vec![],
                total_cost: 0.0,
                cwd: current_dir_label(),
                git_branch: current_git_branch(),
            },
            history: vec![],
            hist_pos: None,
            auto_scroll: true,
            spinner: 0,
            typing_text: String::new(),
            typing_shown: 0,
            extra_commands: vec![],
            completions: vec![],
            completion_sel: 0,
            active_tools: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            approval_prompt: None,
            approval_choice: None,
            cancel_requested: false,
            show_tool_detail: false,
            replay: None,
            workspace_files: None,
            plan: vec![],
            theme: PaneTheme::dark(),
        }
    }

    /// Replace the whole plan with parsed subtasks (labels only, undone).
    pub fn set_plan(&mut self, labels: Vec<String>) {
        self.plan = labels
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .map(TaskItem::new)
            .collect();
    }

    /// Mark the first undone item whose label contains `needle` as done.
    #[allow(dead_code)]
    pub fn mark_done(&mut self, needle: &str) -> bool {
        let n = needle.trim().to_lowercase();
        if let Some(t) = self
            .plan
            .iter_mut()
            .find(|t| !t.done && t.label.to_lowercase().contains(&n))
        {
            t.done = true;
            true
        } else {
            false
        }
    }

    /// Auto-tick undone items whose key words all appear in `text`.
    pub fn plan_auto_tick(&mut self, text: &str) {
        let t = text.to_lowercase();
        const STOP: [&str; 12] = [
            "the", "a", "an", "to", "of", "and", "in", "for", "on", "with", "this", "that",
        ];
        for item in self.plan.iter_mut() {
            if item.done {
                continue;
            }
            let words: Vec<String> = item
                .label
                .to_lowercase()
                .split_whitespace()
                .map(|x| x.trim_matches([',', '(', ')']).to_string())
                .collect();
            let sig: Vec<&String> = words
                .iter()
                .filter(|x| !STOP.contains(&x.as_str()) && x.len() > 2)
                .collect();
            if sig.is_empty() {
                continue;
            }
            if sig.iter().all(|word| t.contains(word.as_str())) {
                item.done = true;
            }
        }
    }
}

fn agent_lines(text: &str) -> Vec<Line<'static>> {
    crate::md::md_lines(text, &|lang, code| code_block_lines(lang, code))
}

fn est_lines(state: &AppState, width: usize) -> usize {
    let w = width.max(10);
    let mut n = 0usize;
    for l in &state.lines {
        match l {
            ChatLine::User(t) => n += 1 + t.len() / w,
            ChatLine::Agent(t) => n += 2 + t.len() / w,
            ChatLine::Tool(_) => n += 1,
            ChatLine::ToolBlock { body, .. } => n += 1 + body.len().min(TOOL_BODY_MAX),
        }
    }
    n
}

/// Max body lines shown for an expanded tool block (keeps the tail).
const TOOL_BODY_MAX: usize = 30;

/// Render one tool call: collapsed summary, or the output tail when expanded.
fn tool_block_lines(summary: &str, body: &[String], expanded: bool) -> Vec<Line<'static>> {
    let mut out = vec![];
    if !expanded {
        let hint = if body.is_empty() {
            String::new()
        } else {
            format!("  ({} dòng — ctrl+o)", body.len())
        };
        out.push(Line::from(vec![
            Span::styled("  ⏺ ", Style::new().fg(Color::DarkGray)),
            Span::raw(summary.to_string()),
            Span::styled(hint, Style::new().fg(Color::DarkGray)),
        ]));
        return out;
    }
    out.push(Line::from(vec![
        Span::styled("  ⏺ ", Style::new().fg(Color::DarkGray)),
        Span::raw(summary.to_string()),
    ]));
    let skip = body.len().saturating_sub(TOOL_BODY_MAX);
    if skip > 0 {
        out.push(Line::from(vec![Span::styled(
            format!("      … (cắt {skip} dòng đầu)"),
            Style::new().fg(Color::DarkGray),
        )]));
    }
    for l in &body[skip..] {
        out.push(Line::from(vec![
            Span::styled("      ", Style::new()),
            Span::styled(l.to_string(), Style::new().fg(Color::Gray)),
        ]));
    }
    out
}

fn chat_pane(frame: &mut Frame, state: &mut AppState, area: Rect) {
    if state.auto_scroll {
        let total = est_lines(state, area.width as usize);
        state.scroll = (total.saturating_sub(area.height as usize)) as u16;
    }
    let mut text = ratatui::text::Text::default();
    for line in &state.lines {
        match line {
            ChatLine::User(t) => {
                // user bubble, right-ish with green "You" label
                text.push_line(Line::from(vec![Span::styled(
                    "  You",
                    Style::new().fg(Color::Green).bold(),
                )]));
                text.push_line(Line::from(vec![Span::styled(
                    t.to_string(),
                    Style::new().fg(Color::Rgb(196, 210, 230)),
                )]));
                text.push_line(Line::raw(""));
            }
            ChatLine::Agent(t) => {
                text.push_line(Line::from(vec![Span::styled(
                    "  AI  ✦",
                    Style::new().fg(Color::Magenta).bold(),
                )]));
                for l in agent_lines(t) {
                    text.push_line(l);
                }
                text.push_line(Line::raw(""));
            }
            ChatLine::Tool(t) => {
                text.push_line(Line::from(vec![
                    Span::styled("  ⏺ ", Style::new().fg(Color::DarkGray)),
                    Span::raw(t.to_string()),
                ]));
            }
            ChatLine::ToolBlock { summary, body } => {
                for l in tool_block_lines(summary, body, state.show_tool_detail) {
                    text.push_line(l);
                }
            }
        }
    }
    // typewriter reveal OUTSIDE the per-line loop, once at the end.
    if !state.typing_text.is_empty() {
        let shown = &state.typing_text[..state.typing_shown.min(state.typing_text.len())];
        text.push_line(Line::from(vec![Span::styled(
            "  AI  ✦",
            Style::new().fg(Color::Magenta).bold(),
        )]));
        text.push_line(Line::from(vec![
            Span::raw(shown.to_string()),
            if state.spinner.is_multiple_of(2) {
                Span::styled("▋", Style::new().fg(Color::Cyan))
            } else {
                Span::raw(" ")
            },
        ]));
    }

    let para = Paragraph::new(text)
        .style(Style::default())
        .wrap(ratatui::widgets::Wrap { trim: true })
        .scroll((state.scroll, 0));
    frame.render_widget(para, area);
}

/// Context window size for a model id (tokens). Conservative defaults.
pub fn context_window(model: &str) -> u64 {
    crate::ui::context_window(model)
}

/// `(percent, bar)` of context used, for an 8-cell gauge.
pub fn context_gauge(last_input: u64, window: u64) -> (u8, String) {
    let pct = ((last_input.saturating_mul(100)) / window.max(1)).min(100) as u8;
    let filled = (usize::from(pct) * 8).div_ceil(100).min(8);
    let bar = format!("{}{}", "▓".repeat(filled), "░".repeat(8 - filled));
    (pct, bar)
}

fn status_panel(frame: &mut Frame, state: &AppState, area: Rect) {
    let mut text = ratatui::text::Text::default();
    text.push_line(Line::from(vec![Span::styled(
        "  STATUS",
        Style::new().fg(Color::Magenta).bold(),
    )]));
    // Loop state: idle / thinking / running tool.
    let running_tool = state
        .active_tools
        .lock()
        .ok()
        .and_then(|g| g.last().cloned());
    let (dot_style, label) = if let Some(t) = running_tool {
        (Style::new().fg(Color::Yellow), format!("tool: {t}"))
    } else if state.processing {
        let c = if state.spinner.is_multiple_of(2) {
            Color::Cyan
        } else {
            Color::DarkGray
        };
        (Style::new().fg(c), "thinking".to_string())
    } else {
        (Style::new().fg(Color::DarkGray), "idle".to_string())
    };
    text.push_line(Line::from(vec![
        Span::styled("  ● ", dot_style),
        Span::styled(label, Style::new().fg(Color::Gray)),
    ]));
    text.push_line(Line::from(vec![Span::raw("")]));
    text.push_line(Line::from(vec![
        Span::styled("dir      ", Style::new().fg(Color::White).bold()),
        Span::raw(state.status.cwd.clone()),
    ]));
    if let Some(b) = &state.status.git_branch {
        text.push_line(Line::from(vec![
            Span::styled("branch   ", Style::new().fg(Color::Magenta).bold()),
            Span::raw(format!("⎇ {b}")),
        ]));
    }
    text.push_line(Line::from(vec![
        Span::styled("provider ", Style::new().fg(Color::Cyan).bold()),
        Span::raw(state.status.provider.clone()),
    ]));
    text.push_line(Line::from(vec![
        Span::styled("model    ", Style::new().fg(Color::Blue).bold()),
        Span::raw(state.status.model.clone()),
    ]));
    text.push_line(Line::from(vec![
        Span::styled("tokens   ", Style::new().fg(Color::Yellow).bold()),
        Span::raw(state.status.total_tokens.to_string()),
    ]));
    text.push_line(Line::from(vec![
        Span::styled("  in/out  ", Style::new().fg(Color::DarkGray)),
        Span::raw(format!(
            "{}/{}",
            state.status.total_input_tokens, state.status.total_output_tokens
        )),
    ]));
    let cost_cell = match state.status.budget_usd {
        Some(cap) => format!("${:.4} / ${cap:.2}", state.status.total_cost),
        None => format!("${:.4}", state.status.total_cost),
    };
    text.push_line(Line::from(vec![
        Span::styled("cost     ", Style::new().fg(Color::Green).bold()),
        Span::raw(cost_cell),
    ]));
    let window = context_window(&state.status.model);
    let (pct, bar) = context_gauge(state.status.last_input_tokens, window);
    let ctx_color = if pct >= 85 {
        Color::Red
    } else if pct >= 60 {
        Color::Yellow
    } else {
        Color::Green
    };
    text.push_line(Line::from(vec![
        Span::styled("ctx      ", Style::new().fg(Color::Cyan).bold()),
        Span::styled(bar, Style::new().fg(ctx_color)),
        Span::styled(format!(" {pct}%"), Style::new().fg(ctx_color)),
    ]));
    frame.render_widget(
        Paragraph::new(text)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .style(Style::default().bg(state.theme.bg_status).fg(Color::White)),
        area,
    );
}

fn tasks_panel(frame: &mut Frame, state: &AppState, area: Rect) {
    let has_plan = !state.plan.is_empty();
    if !state.processing
        && state.status.tools_used.is_empty()
        && state.approval_prompt.is_none()
        && !has_plan
    {
        return;
    }
    let mut text = ratatui::text::Text::default();
    text.push_line(Line::from(vec![Span::styled(
        "  PLAN",
        Style::new().fg(Color::Cyan).bold(),
    )]));
    if has_plan {
        for t in &state.plan {
            let box_mark = if t.done { "[✓]" } else { "[ ]" };
            let col = if t.done { Color::Green } else { Color::White };
            text.push_line(Line::from(vec![
                Span::styled(format!("  {box_mark} "), Style::new().fg(col)),
                Span::styled(t.label.clone(), Style::new().fg(col)),
            ]));
        }
    } else {
        text.push_line(Line::from(vec![Span::styled(
            "  (no plan yet)",
            Style::new().fg(Color::DarkGray),
        )]));
    }
    if let Some(p) = &state.approval_prompt {
        text.push_line(Line::raw(""));
        text.push_line(Line::from(vec![Span::styled(
            "  ⚠ permission",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        )]));
        text.push_line(Line::from(vec![Span::styled(
            "  [y] once · [s] session · [w] always · [n] deny",
            Style::new().fg(Color::Yellow),
        )]));
        for ln in p.split('\n') {
            // Unified-diff coloring for edit previews.
            let style = if ln.starts_with('+') && !ln.starts_with("+++") {
                Style::new().fg(Color::Green)
            } else if ln.starts_with('-') && !ln.starts_with("---") {
                Style::new().fg(Color::Red)
            } else if ln.starts_with("@@") {
                Style::new().fg(Color::Cyan)
            } else {
                Style::new()
            };
            text.push_line(Line::from(vec![
                Span::styled("    ", Style::new().fg(Color::DarkGray)),
                Span::styled(ln.to_string(), style),
            ]));
        }
    }
    let live = {
        match state.active_tools.lock() {
            Ok(g) => g.clone(),
            Err(_) => vec![],
        }
    };
    if !live.is_empty() {
        for t in live.iter().take(4) {
            text.push_line(Line::from(vec![
                Span::styled("  ⠿ ", Style::new().fg(Color::Yellow)),
                Span::raw(t.to_string()),
            ]));
        }
    } else if state.processing {
        text.push_line(Line::from(vec![Span::styled(
            "  ⠿ working...",
            Style::new().fg(Color::Yellow),
        )]));
    }
    frame.render_widget(
        Paragraph::new(text).style(Style::default().bg(state.theme.bg_status).fg(Color::White)),
        area,
    );
}

fn input_pane(frame: &mut Frame, state: &AppState, area: Rect) {
    let prompt_style = Style::new().fg(Color::Green).bold();
    let cur = if state.spinner % 5 < 3 {
        Span::styled("▋", Style::new().fg(Color::Cyan))
    } else {
        Span::raw(" ")
    };
    let mut lines: Vec<Line> = Vec::new();
    if state.input.is_empty() && !state.processing {
        lines.push(Line::from(vec![
            Span::styled("Type a message...", Style::new().fg(Color::DarkGray)),
            cur,
        ]));
    } else {
        let parts: Vec<&str> = state.input.split('\n').collect();
        for (i, part) in parts.iter().enumerate() {
            let is_last = i == parts.len() - 1;
            if is_last {
                lines.push(Line::from(vec![
                    Span::styled("❯ ", prompt_style),
                    Span::raw(part.to_string()),
                    cur.clone(),
                ]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("❯ ", prompt_style),
                    Span::raw(part.to_string()),
                ]));
            }
        }
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(state.theme.bg_input).fg(Color::White)),
        area,
    );
}

pub fn draw(frame: &mut Frame, state: &mut AppState) {
    let area = frame.area();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(68), Constraint::Percentage(32)])
        .split(area);
    let nlines = (state.input.matches('\n').count() as u16) + 1;
    let in_h = nlines.saturating_add(2).min(10);
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(in_h)])
        .split(cols[0]);
    // Right column: status sized to its content at top; tasks fill the rest.
    let r = cols[1];
    let sh = if state.approval_prompt.is_some() {
        r.height.min(9).max(r.height.saturating_mul(2) / 3)
    } else {
        r.height.min(9)
    };
    let status_area = Rect::new(r.x, r.y, r.width, sh);
    let ty = r.y.saturating_add(sh);
    let th = r.height.saturating_sub(sh);
    let tasks_area = Rect::new(r.x, ty, r.width, th);
    chat_pane(frame, state, left[0]);
    input_pane(frame, state, left[1]);
    status_panel(frame, state, status_area);
    tasks_panel(frame, state, tasks_area);
    completion_menu(
        frame,
        &state.completions,
        state.completion_sel,
        left[0].y.saturating_add(left[0].height),
    );
}

pub fn run(
    state: &mut AppState,
    mut on_command: impl FnMut(&mut AppState, String),
    mut poll_events: impl FnMut(&mut AppState),
) -> Result<(), Box<dyn std::error::Error>> {
    let mut terminal = match ratatui::try_init() {
        Ok(t) => t,
        Err(e) => return Err(format!("cannot init terminal: {e}").into()),
    };
    loop {
        // Advance the frame clock every loop tick so UI animations (blinking
        // cursors) run even when idle.
        state.spinner = state.spinner.wrapping_add(1);
        // Advance the typewriter reveal by a few chars per frame.
        if !state.typing_text.is_empty() && state.typing_shown < state.typing_text.len() {
            state.typing_shown = (state.typing_shown + 3).min(state.typing_text.len());
        } else if !state.typing_text.is_empty()
            && state.typing_shown >= state.typing_text.len()
            && !state.processing
        {
            // done revealing (and the turn is over): finalize into an Agent line.
            let done = std::mem::take(&mut state.typing_text);
            state.lines.push(ChatLine::Agent(done));
            state.auto_scroll = true;
        }
        poll_events(state);
        terminal.draw(|f| draw(f, state))?;
        if event::poll(Duration::from_millis(80))? {
            if let Event::Key(k) = event::read()? {
                if k.modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    && k.code == KeyCode::Char('o')
                {
                    state.show_tool_detail = !state.show_tool_detail;
                    continue;
                }
                if k.modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    && k.code == KeyCode::Char('c')
                {
                    if state.processing {
                        state.processing = false;
                    } else {
                        break;
                    }
                    continue;
                }
                // Replay mode: arrows step, f forks, q/Esc leaves.
                if let Some(replay) = &mut state.replay {
                    match k.code {
                        KeyCode::Right | KeyCode::Down | KeyCode::Enter => {
                            replay.pos = (replay.pos + 1).min(replay.steps.len());
                        }
                        KeyCode::Left | KeyCode::Up => {
                            replay.pos = replay.pos.saturating_sub(1);
                        }
                        KeyCode::Char('f') => {
                            replay.fork_at = Some(replay.pos);
                            break;
                        }
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        _ => {}
                    }
                    state.lines = replay.visible_lines();
                    state.lines.push(ChatLine::Tool(format!(
                        "REPLAY {}/{} — ←/→ bước · f fork tại đây · q thoát",
                        replay.pos,
                        replay.steps.len()
                    )));
                    state.auto_scroll = true;
                    continue;
                }
                // A pending approval answers directly to single keys, so a
                // stray keystroke can't end up inside the next prompt.
                if state.approval_prompt.is_some() {
                    match k.code {
                        KeyCode::Char(c @ ('y' | 'n' | 's' | 'w')) => {
                            state.approval_choice = Some(c);
                            continue;
                        }
                        KeyCode::Esc => {
                            state.approval_choice = Some('n');
                            continue;
                        }
                        _ => {}
                    }
                }
                match k.code {
                    KeyCode::Char(c) => {
                        state.input.push(c);
                        update_completions(state);
                    }
                    KeyCode::Backspace => {
                        state.input.pop();
                        update_completions(state);
                    }
                    KeyCode::Enter => {
                        if !state.completions.is_empty() {
                            if let Some(c) = state.completions.get(state.completion_sel) {
                                state.input = c.clone();
                            }
                            state.completions.clear();
                            continue;
                        }
                        let wants_newline = k.modifiers.contains(KeyModifiers::ALT)
                            || k.modifiers.contains(KeyModifiers::SHIFT);
                        // Multi-line composing: Alt or Shift + Enter inserts a new
                        // line; plain Enter always submits.
                        if wants_newline {
                            if !state.input.ends_with('\n') {
                                state.input.push('\n');
                            }
                            continue;
                        }
                        let msg = std::mem::take(&mut state.input);
                        let t = msg.trim();
                        if t == "/exit" {
                            break;
                        }
                        if t == "/clear" {
                            state.lines.clear();
                            state.scroll = 0;
                            continue;
                        }
                        if t.starts_with('/') {
                            on_command(state, msg);
                            state.scroll = 0;
                            continue;
                        }
                        state.auto_scroll = true;
                        if !t.is_empty() {
                            if state.history.last().map(String::as_str) != Some(t) {
                                state.history.push(t.to_string());
                            }
                            state.hist_pos = None;
                            on_command(state, msg);
                        }
                        state.scroll = 0;
                    }
                    // Up/Down: navigate completions when open, else input history.
                    KeyCode::Up => {
                        if !state.completions.is_empty() {
                            let len = state.completions.len();
                            state.completion_sel = if state.completion_sel == 0 {
                                len - 1
                            } else {
                                state.completion_sel - 1
                            };
                            continue;
                        }
                        let n = state.history.len();
                        if n == 0 {
                            continue;
                        }
                        let pos = match state.hist_pos {
                            Some(p) => p.saturating_add(1).min(n - 1),
                            None => 0,
                        };
                        if pos < n {
                            state.input = state.history[n - 1 - pos].clone();
                        }
                        state.hist_pos = Some(pos);
                    }
                    KeyCode::Down => {
                        if !state.completions.is_empty() {
                            let len = state.completions.len();
                            state.completion_sel = (state.completion_sel + 1) % len;
                            continue;
                        }
                        if let Some(p) = state.hist_pos {
                            if p == 0 {
                                state.input.clear();
                                state.hist_pos = None;
                            } else {
                                let np = p - 1;
                                let n = state.history.len();
                                if np < n {
                                    state.input = state.history[n - 1 - np].clone();
                                };
                                state.hist_pos = Some(np);
                            }
                        }
                    }
                    // Chat scroll
                    KeyCode::PageDown => {
                        state.auto_scroll = false;
                        state.scroll = state.scroll.saturating_sub(5);
                    }
                    KeyCode::PageUp => {
                        state.auto_scroll = false;
                        state.scroll += 5;
                    }
                    KeyCode::Esc => {
                        if state.processing {
                            // Cancel the running turn instead of quitting.
                            state.cancel_requested = true;
                        } else if !state.completions.is_empty() {
                            state.completions.clear();
                        } else if state.input.contains('\n') {
                            // Exit multi-line compose: drop the trailing line.
                            if let Some(pos) = state.input.rfind('\n') {
                                state.input.truncate(pos);
                            }
                        } else {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    ratatui::restore();
    Ok(())
}

fn syn_ctx() -> (&'static SyntaxSet, &'static syntect::highlighting::Theme) {
    static SS: OnceLock<SyntaxSet> = OnceLock::new();
    static TH: OnceLock<syntect::highlighting::Theme> = OnceLock::new();
    let ss = SS.get_or_init(SyntaxSet::load_defaults_newlines);
    let th = TH.get_or_init(|| {
        let ts = ThemeSet::load_defaults();
        ts.themes["base16-ocean.dark"].clone()
    });
    (ss, th)
}

fn syn_color(c: SynColor) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

/// Highlight one code line using syntect, returning ratatui Spans.
fn hl_spans(
    ss: &SyntaxSet,
    theme: &Theme,
    syntax: &SyntaxReference,
    line: &str,
) -> Vec<Span<'static>> {
    let mut hl = HighlightLines::new(syntax, theme);
    let mut out = Vec::new();
    if let Ok(ranges) = hl.highlight_line(line, ss) {
        for (st, text) in ranges {
            let mut style = Style::default();
            style = style.fg(syn_color(st.foreground));
            if st.font_style.contains(SynFont::BOLD) {
                style = style.add_modifier(Modifier::BOLD);
            }
            if st.font_style.contains(SynFont::ITALIC) {
                style = style.add_modifier(Modifier::ITALIC);
            }
            out.push(Span::styled(text.to_string(), style));
        }
    }
    out
}

/// Render a fenced code block with real syntax highlighting.
fn code_block_lines(lang: &str, code: &str) -> Vec<Line<'static>> {
    let (ss, theme) = syn_ctx();
    let syntax = ss
        .find_syntax_by_token(lang)
        .or_else(|| ss.find_syntax_by_name(lang))
        .unwrap_or_else(|| ss.find_syntax_plain_text());
    let mut out = Vec::new();
    for codeline in code.split('\n') {
        out.push(Line::from(hl_spans(ss, theme, syntax, codeline)));
    }
    out
}

pub const SLASH_COMMANDS: [&str; 17] = [
    "/revert",
    "/help",
    "/provider ",
    "/budget ",
    "/clear",
    "/cost",
    "/model ",
    "/compact",
    "/undo",
    "/sessions",
    "/resume ",
    "/remember ",
    "/plan ",
    "/todo",
    "/theme",
    "/export ",
    "/exit",
];

/// Workspace files for the @ picker: `git ls-files` (respects .gitignore),
/// falling back to a shallow readdir walk. Capped to keep the TUI snappy.
fn workspace_file_list() -> Vec<String> {
    if let Ok(out) = std::process::Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .output()
    {
        if out.status.success() {
            let files: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .take(5_000)
                .map(str::to_string)
                .collect();
            if !files.is_empty() {
                return files;
            }
        }
    }
    let mut files = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(".")];
    while let Some(dir) = stack.pop() {
        if files.len() >= 2_000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(stripped) = path.strip_prefix(".") {
                files.push(stripped.display().to_string());
            }
        }
    }
    files
}

/// Case-insensitive subsequence match (simple fuzzy): all of `needle`'s
/// characters appear in order inside `hay`.
pub fn fuzzy_match(hay: &str, needle: &str) -> bool {
    let hay = hay.to_lowercase();
    let mut it = hay.chars();
    needle
        .to_lowercase()
        .chars()
        .all(|c| it.by_ref().any(|h| h == c))
}

/// The trailing `@token` of the input, when the cursor sits in one.
pub fn at_token(input: &str) -> Option<&str> {
    let tail = input.rsplit(char::is_whitespace).next().unwrap_or(input);
    tail.strip_prefix('@')
        .filter(|rest| !rest.contains('@'))
        .map(|_| tail)
}

/// Recompute the autocomplete list based on the current input.
pub fn update_completions(state: &mut AppState) {
    // @file picker: fuzzy-match workspace files on the trailing @token.
    if let Some(token) = at_token(&state.input).map(str::to_string) {
        let needle = token.trim_start_matches('@').to_string();
        let files = state
            .workspace_files
            .get_or_insert_with(|| std::rc::Rc::new(workspace_file_list()))
            .clone();
        let mut matches: Vec<String> = files
            .iter()
            .filter(|f| fuzzy_match(f, &needle))
            .take(8)
            .map(|f| {
                let mut full = state.input.clone();
                let cut = full.len() - token.len();
                full.truncate(cut);
                full.push('@');
                full.push_str(f);
                full
            })
            .collect();
        if matches.is_empty() {
            matches.clear();
        }
        if state.completion_sel >= matches.len() {
            state.completion_sel = 0;
        }
        state.completions = matches;
        return;
    }
    if !state.input.starts_with("/") || state.input.contains(' ') {
        state.completions.clear();
        state.completion_sel = 0;
        return;
    }
    let prefix = &state.input;
    let mut matches: Vec<String> = SLASH_COMMANDS
        .iter()
        .map(|c| c.to_string())
        .chain(state.extra_commands.iter().cloned())
        .filter(|c| c.starts_with(prefix.as_str()))
        .collect();
    if matches.is_empty() {
        matches.push(prefix.to_string());
    }
    if state.completion_sel >= matches.len() {
        state.completion_sel = 0;
    }
    state.completions = matches;
}

fn completion_menu(frame: &mut Frame, completions: &[String], selected: usize, anchor_y: u16) {
    if completions.is_empty() {
        return;
    }
    let shown = completions.len().min(5);
    let w = 24u16;
    let mut h = (shown as u16) + 2;
    let x = 1u16;
    // Keep the menu within the terminal height.
    let max_h = frame
        .area()
        .height
        .saturating_sub(anchor_y)
        .saturating_sub(1)
        .max(3);
    if h > max_h {
        h = max_h;
    }
    let y = anchor_y.min(frame.area().height.saturating_sub(h));
    let popup = Rect::new(x, y, w, h);
    let mut text = ratatui::text::Text::default();
    for (i, c) in completions.iter().take(shown).enumerate() {
        let sel = i == selected % completions.len();
        let st = if sel {
            Style::new().fg(Color::Black).bg(Color::Cyan)
        } else {
            Style::new().fg(Color::White)
        };
        text.push_line(Line::from(vec![Span::styled(c.clone(), st)]));
    }
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(Color::Cyan)),
            )
            .bg(Color::Indexed(236)),
        popup,
    );
}

#[cfg(test)]
mod tests {

    #[test]
    fn pane_theme_dark_and_light_differ() {
        let d = PaneTheme::dark();
        let l = PaneTheme::light();
        assert_ne!(d.bg_status, l.bg_status);
        assert_ne!(d.bg_input, l.bg_input);
    }
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    #[test]
    fn capture_frame() {
        let mut st = AppState::new("litellm", "DeepSeek-V4-Flash");
        st.lines.push(ChatLine ::User("this is a very long user message that should definitely wrap onto multiple lines within the chat pane so we can confirm paragraph wrapping works correctly".into()));
        st.lines.push(ChatLine::Agent(
            "Here is code:\n```rust\nfn main(){}\n```".into(),
        ));
        st.lines.push(ChatLine::Tool("Bash echo hi".into()));
        st.input = "line one\nline two".to_string();
        st.set_plan(vec![
            "write code".to_string(),
            "test it".to_string(),
            "commit".to_string(),
        ]);
        st.plan[0].done = true;
        st.processing = true;
        st.spinner = 2;
        st.typing_text = "streaming demo: This is revealed gradually.".to_string();
        st.typing_shown = 28;
        st.input = "/c".to_string();
        update_completions(&mut st);
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &mut st)).unwrap();
        let buf = terminal.backend().buffer();
        let area = buf.area;
        let mut lines = Vec::new();
        for y in 0..area.height {
            let mut row = String::new();
            for x in 0..area.width {
                row.push(buf[(x, y)].symbol().chars().next().unwrap_or(' '));
            }
            lines.push(row.trim_end().to_string());
        }
        let out = lines.join("\n");
        std::fs::write("/tmp/harxes_tui_frame.txt", out).unwrap();
        assert!(lines.len() > 5);
    }

    #[test]
    fn fuzzy_and_at_token_behave() {
        assert!(fuzzy_match("src/main.rs", "smr"));
        assert!(fuzzy_match("Cargo.toml", "cargo"));
        assert!(!fuzzy_match("Cargo.toml", "xyz"));
        assert_eq!(at_token("fix @src/ma"), Some("@src/ma"));
        assert_eq!(at_token("fix @src/ma then"), None);
        assert_eq!(at_token("no mention"), None);
        assert_eq!(at_token("mail a@b"), None);
    }

    #[test]
    fn context_gauge_scales_and_clamps() {
        assert_eq!(context_window("claude-sonnet-4-5"), 200_000);
        assert_eq!(context_window("gpt-5"), 128_000);
        let (pct, bar) = context_gauge(100_000, 200_000);
        assert_eq!(pct, 50);
        assert_eq!(bar, "▓▓▓▓░░░░");
        let (pct, _) = context_gauge(999_999, 128_000);
        assert_eq!(pct, 100);
        let (pct, bar) = context_gauge(0, 200_000);
        assert_eq!(pct, 0);
        assert_eq!(bar, "░░░░░░░░");
    }

    #[test]
    fn tool_block_collapses_to_summary_with_hint() {
        let body: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
        let collapsed = tool_block_lines("bash: cargo test", &body, false);
        assert_eq!(collapsed.len(), 1);
        let text: String = collapsed[0].spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        assert!(text.contains("bash: cargo test"));
        assert!(text.contains("40 dòng"));

        let expanded = tool_block_lines("bash: cargo test", &body, true);
        // summary + "cắt 10 dòng" marker + 30 tail lines
        assert_eq!(expanded.len(), 32);
        let tail: String = expanded.last().unwrap().spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(tail.contains("line 39"));
    }
}
