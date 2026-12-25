//! Screen layout: the conversation, then the live status, then the message
//! box, a menu or an approval.

use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::render::{self, elide, Palette, View};
use super::{App, Menu, MenuKind, NoteLine, Suggestion};
use crate::compose::PermissionMode;
use crate::{steps, workflow};

/// Drawn lines that only change when their key does.
#[derive(Default)]
pub struct Cache {
    done_key: Option<(u64, usize, bool, bool)>,
    done: Vec<Line<'static>>,
    live_key: Option<(u64, usize, usize, usize, bool)>,
    live: Vec<Line<'static>>,
}

/// Lines under the conversation, and where the cursor goes in them.
struct Panel {
    lines: Vec<Line<'static>>,
    cursor: Option<(usize, usize)>,
}

impl App {
    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 20 || area.height < 6 {
            frame.render_widget("Window too small", area);
            return;
        }
        let view = View {
            width: area.width as usize,
            detail: self.detail,
            palette: self.palette,
        };
        self.refresh_cache(view);
        let mut panel = self.panel(view, area.height as usize);
        // The end of the panel holds the input, so cut from the top.
        let most = area.height as usize - 1;
        if panel.lines.len() > most {
            let cut = panel.lines.len() - most;
            panel.lines.drain(..cut);
            panel.cursor = panel
                .cursor
                .and_then(|(row, column)| Some((row.checked_sub(cut)?, column)));
        }

        let room = area.height as usize - panel.lines.len();
        let total = self.cache.done.len() + self.cache.live.len();
        let last = total.saturating_sub(room);
        let top = self.top.map_or(last, |top| top.min(last));
        self.content_rows = total;
        self.view_rows = room;
        let conversation = self.cache.done.iter().chain(&self.cache.live);
        for (row, line) in conversation.skip(top).take(room).enumerate() {
            put(frame, area, row, line);
        }
        // The message box sits right after a short conversation.
        let start = room.min(total);
        for (row, line) in panel.lines.iter().enumerate() {
            put(frame, area, start + row, line);
        }
        if let Some((row, column)) = panel.cursor {
            let y = area.y + (start + row) as u16;
            let x = area.x + (column as u16).min(area.width - 1);
            frame.set_cursor_position(Position::new(x, y));
        }
        self.draw_selection(frame);
        if !self.truecolor {
            for cell in &mut frame.buffer_mut().content {
                cell.fg = to_256(cell.fg);
                cell.bg = to_256(cell.bg);
            }
        }
    }

    fn refresh_cache(&mut self, view: View) {
        let key = (self.revision, view.width, view.detail, view.palette.dark);
        if self.cache.done_key != Some(key) {
            self.cache.done = self.finished_lines(view);
            self.cache.done_key = Some(key);
            self.cache.live_key = None;
        }
        let live = self
            .chat
            .engine
            .as_ref()
            .and_then(|engine| engine.live.lock().ok());
        let Some(live) = live else {
            self.cache.live.clear();
            return;
        };
        // A summary being written is not part of the conversation.
        let compacting = self.chat.turn.as_ref().is_some_and(|turn| turn.compacting);
        let (steps, text) = if compacting {
            (0, 0)
        } else {
            (live.messages.len(), live.text.len())
        };
        let key = (self.revision, steps, text, view.width, view.detail);
        if self.cache.live_key != Some(key) {
            let mut lines = render::messages(&live.messages[..steps], view, true).concat();
            if text > 0 && !live.text.trim().is_empty() {
                lines.extend(render::reply(&live.text, view));
            }
            self.cache.live = lines;
            self.cache.live_key = Some(key);
        }
    }

    /// The header, finished messages, and command output between them.
    fn finished_lines(&self, view: View) -> Vec<Line<'static>> {
        let palette = view.palette;
        let mut out = self.header(view);
        if let Some(summary) = workflow::summary(&self.chat.transcript) {
            if view.detail {
                out.extend(render::reply(summary, view));
            } else {
                out.push(Line::default());
                let text = "  Earlier messages were summarized (ctrl+o to read the summary)";
                out.push(Line::styled(elide(text, view.width), palette.dim()));
            }
        }
        let drawn = render::messages(&self.chat.transcript, view, false);
        let end = drawn.len();
        for (index, lines) in drawn.into_iter().enumerate() {
            self.push_notes(&mut out, |after| after == index, view);
            out.extend(lines);
        }
        self.push_notes(&mut out, |after| after >= end, view);
        if let Some(error) = &self.chat.error {
            out.push(Line::default());
            if error == crate::chat::INTERRUPTED {
                push_wrapped(&mut out, error, palette.dim(), view.width);
                out.push(Line::styled("  /retry to continue", palette.dim()));
            } else {
                let text = format!("The reply failed: {}", render::clean(error));
                push_wrapped(&mut out, &text, Style::new().fg(palette.err), view.width);
                out.push(Line::styled(
                    "  /retry to try again · /model to switch model",
                    palette.dim(),
                ));
            }
        }
        out
    }

    fn header(&self, view: View) -> Vec<Line<'static>> {
        let palette = view.palette;
        let folder = self
            .chat
            .workspace
            .as_ref()
            .map(|path| {
                let path = path.display().to_string();
                match std::env::var("HOME") {
                    Ok(home) if path.starts_with(&home) => path.replacen(&home, "~", 1),
                    _ => path,
                }
            })
            .unwrap_or_default();
        let accent = Style::new().fg(palette.accent);
        vec![
            Line::from(vec![
                Span::styled("✻ ", accent),
                Span::styled("Harxes", accent.add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {}", env!("CARGO_PKG_VERSION")), palette.dim()),
            ]),
            Line::styled(elide(&format!("  {folder}"), view.width), palette.dim()),
        ]
    }

    fn push_notes(&self, out: &mut Vec<Line<'static>>, wanted: impl Fn(usize) -> bool, view: View) {
        for note in self.notes.iter().filter(|note| wanted(note.after)) {
            out.push(Line::default());
            for line in &note.lines {
                match line {
                    NoteLine::Text(text) => {
                        push_wrapped(out, &render::clean(text), view.palette.dim(), view.width);
                    }
                    NoteLine::Error(text) => {
                        let style = Style::new().fg(view.palette.err);
                        push_wrapped(out, &render::clean(text), style, view.width);
                    }
                    NoteLine::Markdown(text) => {
                        let mut lines = render::reply(text, view).split_off(1);
                        // The bullet marks the agent's own words.
                        if let Some(bullet) = lines[0].spans.first_mut() {
                            bullet.content = "  ".into();
                        }
                        out.extend(lines);
                    }
                    NoteLine::Diff(diff) => {
                        for line in render::diff_lines(diff, view, 60) {
                            for mut row in render::wrap(line, view.width - 4, 0) {
                                row.spans.insert(0, Span::raw("    "));
                                out.push(row);
                            }
                        }
                    }
                }
            }
        }
    }

    fn panel(&self, view: View, height: usize) -> Panel {
        let mut lines = vec![Line::default()];
        if self.approval.is_none() {
            self.push_activity(&mut lines, view);
        }
        let mut panel = Panel {
            lines,
            cursor: None,
        };
        if self.approval.is_some() {
            self.push_approval(&mut panel, view, height);
        } else if let Some(menu) = &self.menu {
            push_menu(&mut panel, menu, view);
        } else if let Some(prompt) = &self.prompt {
            push_prompt(&mut panel, prompt, view);
        } else {
            self.push_input(&mut panel, view, height);
        }
        panel
    }

    fn push_activity(&self, out: &mut Vec<Line<'static>>, view: View) {
        let palette = view.palette;
        let Some(turn) = &self.chat.turn else {
            return;
        };
        let running = self
            .chat
            .engine
            .as_ref()
            .and_then(|engine| engine.active_tools.lock().ok().map(|tools| tools.clone()))
            .unwrap_or_default();
        let doing = match steps::retry_note(&running) {
            Some(note) => elide(&note, view.width.saturating_sub(28)),
            None if turn.compacting => "Summarizing".into(),
            None if running.is_empty() => "Thinking".into(),
            None => "Working".into(),
        };
        const FRAMES: [&str; 6] = ["·", "✢", "✳", "✻", "✳", "✢"];
        let elapsed = turn.started.elapsed();
        let frame = FRAMES[(elapsed.as_millis() / 160) as usize % FRAMES.len()];
        out.push(Line::from(vec![
            Span::styled(
                format!("{frame} {doing}… "),
                Style::new().fg(palette.accent),
            ),
            Span::styled(
                format!("({} · esc to stop)", steps::elapsed(elapsed.as_secs())),
                palette.dim(),
            ),
        ]));
        let live = self
            .chat
            .engine
            .as_ref()
            .and_then(|engine| engine.live.lock().ok())
            .map(|live| live.messages.clone())
            .unwrap_or_default();
        let items = workflow::current_todo(self.chat.transcript.iter().chain(&live));
        let rows = render::checklist(&items, palette);
        // Keep the work in progress in sight when the list is long.
        const SHOWN: usize = 8;
        let done = items
            .iter()
            .take_while(|item| {
                item.status
                    == harxes_core_domain::domain::services::tool_protocol::TodoStatus::Completed
            })
            .count();
        if done < items.len() {
            let skip = done.saturating_sub(2).min(rows.len().saturating_sub(SHOWN));
            let hidden = rows.len().saturating_sub(SHOWN);
            for mut row in rows.into_iter().skip(skip).take(SHOWN) {
                row.spans.insert(0, Span::raw("  "));
                out.push(render::wrap(row, view.width, 4).swap_remove(0));
            }
            if hidden > 0 {
                out.push(Line::styled(format!("    … {hidden} more"), palette.dim()));
            }
        }
        for text in &self.chat.queue {
            let text = elide(&text.replace('\n', " "), view.width.saturating_sub(9));
            out.push(Line::styled(format!("  Next: {text}"), palette.dim()));
        }
        out.push(Line::default());
    }

    fn push_approval(&self, panel: &mut Panel, view: View, height: usize) {
        let Some(approval) = &self.approval else {
            return;
        };
        let palette = view.palette;
        let (title, body) = steps::describe_approval(&approval.description);
        let out = &mut panel.lines;
        out.push(rule(view.width, palette.warn));
        let bold = Style::new().add_modifier(Modifier::BOLD);
        push_wrapped(out, &render::clean(&title), bold, view.width);
        out.push(Line::default());
        // Every row can be reached: this is what is being approved.
        let whole = View {
            detail: true,
            ..view
        };
        let rows: Vec<Line> = render::diff_lines(&body, whole, usize::MAX)
            .into_iter()
            .flat_map(|line| render::wrap(line, view.width - 4, 0))
            .collect();
        let options = approval.options();
        let room = height.saturating_sub(options.len() + 8).max(3);
        let last = rows.len().saturating_sub(room);
        let top = approval.scroll.min(last);
        let total = rows.len();
        for mut row in rows.into_iter().skip(top).take(room) {
            row.spans.insert(0, Span::raw("  "));
            out.push(row);
        }
        out.push(if last > 0 {
            let shown = top + room.min(total);
            Line::styled(
                format!("  {shown} of {total} rows · scroll to see the rest"),
                Style::new().fg(palette.warn),
            )
        } else {
            Line::default()
        });
        for (index, option) in options.iter().enumerate() {
            let selected = index == approval.selected;
            let text = elide(&format!("{}. {option}", index + 1), view.width - 2);
            out.push(choice(text, "", selected, palette));
        }
        out.push(Line::styled(
            elide("  enter to choose · esc to stop the reply", view.width),
            palette.dim(),
        ));
    }

    fn push_input(&self, panel: &mut Panel, view: View, height: usize) {
        let palette = view.palette;
        let ink = mode_ink(self.chat.mode, palette);
        panel.lines.push(rule(view.width, ink));
        let (rows, (row, column)) = self.editor.rows(view.width.saturating_sub(3).max(4));
        let most = (height / 3).clamp(1, 12);
        // Scroll a long message so the cursor stays visible.
        let top = (row + 1).saturating_sub(most);
        panel.cursor = Some((panel.lines.len() + row - top, column + 2));
        for (index, text) in rows.iter().enumerate().skip(top).take(most) {
            let mark = if index == 0 { "❯ " } else { "  " };
            let mut spans = vec![Span::raw(mark), Span::raw(render::clean(text))];
            if self.editor.is_empty() {
                let hint = if self.chat.busy() {
                    "Add a message to send next"
                } else {
                    "Describe a task, @ for files, / for commands"
                };
                spans.push(Span::styled(elide(hint, view.width - 3), palette.dim()));
            }
            panel.lines.push(Line::from(spans));
        }
        panel.lines.push(rule(view.width, ink));
        if self.suggestions.is_empty() {
            panel.lines.push(self.footer(view));
        } else {
            self.push_suggestions(&mut panel.lines, view);
        }
    }

    fn push_suggestions(&self, out: &mut Vec<Line<'static>>, view: View) {
        const SHOWN: usize = 8;
        let top = (self.suggestion + 1).saturating_sub(SHOWN);
        let shown = self.suggestions.iter().enumerate().skip(top).take(SHOWN);
        for (index, item) in shown {
            let (label, detail) = match item {
                Suggestion::Command(name, about, _) => (format!("/{name:<14}"), about.as_str()),
                Suggestion::File(path) => (path.clone(), ""),
            };
            let label = elide(&label, view.width - 3);
            let room = view.width.saturating_sub(label.width() + 4);
            let detail = elide(detail, room);
            out.push(choice(
                label,
                &detail,
                index == self.suggestion,
                view.palette,
            ));
        }
    }

    fn footer(&self, view: View) -> Line<'static> {
        let palette = view.palette;
        let toast = self
            .toast
            .as_ref()
            .filter(|(_, until)| std::time::Instant::now() < *until);
        let (left, ink) = match (toast, self.chat.mode) {
            (Some((text, _)), _) => (text.clone(), palette.accent),
            _ if self.top.is_some() => ("Scrolled up · esc for the latest".into(), palette.dim),
            (_, PermissionMode::Ask) => ("shift+tab to switch mode".into(), palette.dim),
            (_, PermissionMode::Auto) => (
                "Skipping approvals: commands run without asking".into(),
                palette.err,
            ),
            (_, mode) => (
                format!("{} (shift+tab)", mode.label()),
                mode_ink(mode, palette),
            ),
        };
        let mut right = Vec::new();
        if let Some(branch) = &self.branch {
            right.push(branch.clone());
        }
        right.push(self.model_name());
        let percent = self.chat.context_percent();
        if percent > 0 {
            right.push(format!("{percent}% context"));
        }
        if let Some(cap) = self.budget {
            right.push(format!("${:.2} of ${cap:.2}", self.chat.cost_usd()));
        } else if !self.chat.on_plan() && self.chat.cost_usd() >= 0.005 {
            right.push(format!("${:.2}", self.chat.cost_usd()));
        }
        // Drop the least useful parts first when the window is narrow.
        let left = elide(&format!("  {left}"), view.width);
        let room = view.width.saturating_sub(left.width() + 3);
        while !right.is_empty() && right.join(" · ").width() > room {
            right.remove(0);
        }
        let right = right.join(" · ");
        let gap = view.width.saturating_sub(left.width() + right.width() + 1);
        let right_ink = if percent >= 80 {
            palette.warn
        } else {
            palette.dim
        };
        Line::from(vec![
            Span::styled(left, Style::new().fg(ink)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, Style::new().fg(right_ink)),
        ])
    }

    fn model_name(&self) -> String {
        let model = &self.chat.model;
        let named = self
            .models
            .iter()
            .flat_map(|(_, models)| models)
            .find(|(id, _)| id == model)
            .map(|(_, name)| name.clone());
        match named {
            _ if model == "auto" => format!("{} auto", self.chat.provider_id),
            Some(name) => name,
            None => model.clone(),
        }
    }

    /// Mark the selected cells and collect their text.
    fn draw_selection(&mut self, frame: &mut Frame) {
        let Some((start, end)) = self.selection.filter(|(start, end)| start != end) else {
            return;
        };
        let area = frame.area();
        let ((x0, y0), (x1, y1)) = if (start.1, start.0) <= (end.1, end.0) {
            (start, end)
        } else {
            (end, start)
        };
        let buffer = frame.buffer_mut();
        let mut rows = Vec::new();
        for y in y0..=y1.min(area.bottom() - 1) {
            let from = if y == y0 { x0 } else { 0 };
            let to = if y == y1 { x1 } else { area.right() - 1 };
            let mut text = String::new();
            // A wide character leaves an empty cell after it.
            let mut skip = 0;
            for x in from..=to.min(area.right() - 1) {
                let cell = &mut buffer[(x, y)];
                if skip == 0 {
                    text.push_str(cell.symbol());
                    skip = cell.symbol().width().saturating_sub(1);
                } else {
                    skip -= 1;
                }
                cell.modifier.insert(Modifier::REVERSED);
            }
            rows.push(text.trim_end().to_string());
        }
        self.selected_text = rows.join("\n");
    }
}

fn mode_ink(mode: PermissionMode, palette: Palette) -> Color {
    match mode {
        PermissionMode::Ask => palette.dim,
        PermissionMode::AcceptEdits => palette.ok,
        PermissionMode::Plan => Color::Cyan,
        PermissionMode::Auto => palette.err,
    }
}

fn put(frame: &mut Frame, area: Rect, row: usize, line: &Line) {
    let row = row as u16;
    if row < area.height {
        frame.render_widget(line, Rect::new(area.x, area.y + row, area.width, 1));
    }
}

fn rule(width: usize, ink: Color) -> Line<'static> {
    Line::styled("─".repeat(width), Style::new().fg(ink))
}

fn push_wrapped(out: &mut Vec<Line<'static>>, text: &str, style: Style, width: usize) {
    for line in text.lines() {
        for mut row in render::wrap(Line::raw(line.to_string()), width - 2, 0) {
            row.spans.insert(0, Span::raw("  "));
            out.push(row.style(style));
        }
    }
}

/// One row of a menu or picker.
fn choice(label: String, detail: &str, selected: bool, palette: Palette) -> Line<'static> {
    let (mark, style) = if selected {
        let style = Style::new().fg(palette.accent).add_modifier(Modifier::BOLD);
        ("❯ ", style)
    } else {
        ("  ", Style::new())
    };
    let mut spans = vec![Span::styled(mark, style), Span::styled(label, style)];
    if !detail.is_empty() {
        spans.push(Span::styled(format!("  {detail}"), palette.dim()));
    }
    Line::from(spans)
}

fn push_prompt(panel: &mut Panel, prompt: &super::Prompt, view: View) {
    let palette = view.palette;
    let out = &mut panel.lines;
    out.push(rule(view.width, palette.accent));
    let bold = Style::new().add_modifier(Modifier::BOLD);
    push_wrapped(out, &format!("  {}", prompt.title()), bold, view.width);
    let hint = format!("  {}", prompt.hint());
    push_wrapped(out, &hint, palette.dim(), view.width);
    out.push(Line::default());
    let shown = prompt.shown();
    // The end is what is being typed.
    let extra = shown.chars().count().saturating_sub(view.width - 4);
    let shown: String = shown.chars().skip(extra).collect();
    panel.cursor = Some((out.len(), shown.width() + 2));
    out.push(Line::raw(format!("❯ {shown}")));
    out.push(rule(view.width, palette.accent));
    let keys = "  enter to continue · esc to cancel";
    out.push(Line::styled(elide(keys, view.width), palette.dim()));
}

fn push_menu(panel: &mut Panel, menu: &Menu, view: View) {
    let palette = view.palette;
    let title = match menu.kind {
        MenuKind::Model => "Choose a model",
        MenuKind::Provider => "Choose a provider",
        MenuKind::Login => "Connect to a provider",
        MenuKind::Session => "Open an earlier chat",
        MenuKind::Permissions => "What needs your approval",
    };
    let out = &mut panel.lines;
    out.push(rule(view.width, palette.accent));
    let bold = Style::new().add_modifier(Modifier::BOLD);
    out.push(Line::styled(format!("  {title}"), bold));
    if !menu.filter.is_empty() {
        out.push(Line::raw(elide(
            &format!("  Search: {}", menu.filter),
            view.width,
        )));
    }
    out.push(Line::default());
    let matches = menu.matches();
    if menu.loading {
        out.push(Line::styled("  Loading models…", palette.dim()));
    } else if matches.is_empty() {
        out.push(Line::styled("  No match", palette.dim()));
    }
    const SHOWN: usize = 10;
    let top = (menu.selected + 1).saturating_sub(SHOWN);
    let longest = matches.iter().map(|item| item.label.width()).max();
    let column = longest.unwrap_or(0).min(view.width / 2);
    for (index, item) in matches.iter().enumerate().skip(top).take(SHOWN) {
        let mut label = elide(&render::clean(&item.label), column);
        label.push_str(&" ".repeat(column.saturating_sub(label.width())));
        let detail = elide(&item.detail, view.width.saturating_sub(column + 5));
        out.push(choice(label, &detail, index == menu.selected, palette));
    }
    if matches.len() > SHOWN {
        let text = format!("  {} of {}", menu.selected + 1, matches.len());
        out.push(Line::styled(text, palette.dim()));
    }
    out.push(Line::default());
    out.push(Line::styled(
        elide(
            "  type to search · enter to choose · esc to cancel",
            view.width,
        ),
        palette.dim(),
    ));
}

pub fn replay_frame(
    frame: &mut Frame,
    lines: &[Line<'static>],
    position: usize,
    total: usize,
    palette: Palette,
) {
    let area = frame.area();
    let room = area.height.saturating_sub(2) as usize;
    let top = lines.len().saturating_sub(room);
    for (row, line) in lines.iter().skip(top).enumerate() {
        put(frame, area, row, line);
    }
    let footer = format!("  Step {position} of {total} · ←/→ move · f fork here · q quit");
    let footer = Line::styled(elide(&footer, area.width as usize), palette.dim());
    put(frame, area, room + 1, &footer);
}

/// Nearest xterm-256 colour, for terminals without 24-bit colour.
fn to_256(color: Color) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    let (low, high) = (r.min(g).min(b), r.max(g).max(b));
    if high - low < 12 {
        // The grey ramp runs from 8 to 238 in steps of 10.
        let grey = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
        return match grey {
            0..=3 => Color::Indexed(16),
            4..=243 => Color::Indexed(232 + ((grey.saturating_sub(3)) / 10).min(23) as u8),
            _ => Color::Indexed(231),
        };
    }
    let step = |value: u8| match value {
        0..=47 => 0,
        48..=114 => 1,
        value => (value - 35) / 40,
    };
    Color::Indexed(16 + 36 * step(r) + 6 * step(g) + step(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_fall_back_to_the_nearest_of_256() {
        assert_eq!(to_256(Color::Rgb(255, 0, 0)), Color::Indexed(196));
        assert_eq!(to_256(Color::Rgb(55, 55, 53)), Color::Indexed(237));
        assert_eq!(to_256(Color::Cyan), Color::Cyan);
    }
}
