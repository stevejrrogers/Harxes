//! The conversation: messages, tool cards, live progress and approvals.

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use harxes_core_domain::domain::services::tool_protocol::{parse_todo, TodoItem, TodoStatus};
use harxes_core_domain::domain::value_objects::{Message, Role, ToolCall};

use crate::compose::{PermissionMode, RequestKind};
use crate::theme::{self, pal, semibold};
use crate::views::column;
use crate::widgets::{self, icon_button, Icon, Kind};
use crate::{markdown, workflow, DesktopApp};
use harxes_core_domain::ports::ConfigStorePort;

impl DesktopApp {
    pub(crate) fn render_messages(&mut self, ctx: &egui::Context) {
        let mut edit = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal().bg))
            .show(ctx, |ui| {
                if self.chat.is_empty() {
                    self.render_welcome(ui);
                    return;
                }
                let (steps, text) = self
                    .chat
                    .engine
                    .as_ref()
                    .and_then(|engine| engine.live.lock().ok())
                    .map(|live| (live.messages.clone(), live.text.clone()))
                    .unwrap_or_default();
                egui::ScrollArea::vertical()
                    .id_salt(&self.chat.id)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(16.0);
                        column(ui, |ui| {
                            if let Some(summary) = workflow::summary(&self.chat.transcript) {
                                summary_card(ui, summary);
                            }
                            let editable = !self.chat.busy();
                            let drawn = |message: &Message| {
                                !matches!(message.role, Role::Tool | Role::System)
                            };
                            for (index, message) in self.chat.transcript.iter().enumerate() {
                                if !drawn(message) {
                                    continue;
                                }
                                let later = &self.chat.transcript[index..];
                                let clicked = ui
                                    .push_id(index, |ui| {
                                        show_message(ui, message, later, editable, false)
                                    })
                                    .inner;
                                if clicked {
                                    edit = Some(index);
                                }
                            }
                            for (index, message) in steps.iter().enumerate() {
                                if !drawn(message) {
                                    continue;
                                }
                                ui.push_id(("live", index), |ui| {
                                    show_message(ui, message, &steps[index..], false, true)
                                });
                            }
                            if !text.is_empty() {
                                markdown::render(ui, &text);
                            }
                            self.activity(ui, !text.is_empty());
                            self.approval_card(ui);
                            self.error_card(ui);
                        });
                        ui.add_space(24.0);
                    });
            });
        if let Some(index) = edit {
            self.edit_message(index);
        }
    }

    /// What the running turn is doing right now.
    fn activity(&self, ui: &mut egui::Ui, writing: bool) {
        let Some(turn) = &self.chat.turn else {
            return;
        };
        if self.chat.waiting_for_approval() {
            return;
        }
        let running = self
            .chat
            .engine
            .as_ref()
            .and_then(|engine| engine.active_tools.lock().ok().map(|active| active.len()))
            .unwrap_or(0);
        let doing = match running {
            _ if turn.compacting => "Summarizing this chat",
            0 if writing => "Writing",
            0 => "Thinking",
            _ => "Working",
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            widgets::thinking_dots(ui);
            ui.label(
                RichText::new(format!(
                    "{doing} · {}",
                    elapsed(turn.started.elapsed().as_secs())
                ))
                .size(13.0)
                .color(pal().text_faint),
            );
        });
    }

    fn approval_card(&mut self, ui: &mut egui::Ui) {
        let Some(gate) = self.chat.engine.as_ref().map(|engine| engine.gate.clone()) else {
            return;
        };
        let (Some(description), Some(kind)) = (gate.has_pending(), gate.pending_kind()) else {
            return;
        };
        let (title, body) = describe_approval(&description);
        let p = pal();
        ui.add_space(10.0);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border_strong))
            .corner_radius(CornerRadius::same(14))
            .shadow(theme::shadow())
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, p.warn);
                    ui.label(RichText::new(title).font(semibold(15.0)));
                });
                ui.add_space(4.0);
                preview_frame(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("approval-preview")
                        .max_height(320.0)
                        // Rows inside `column` report no spare height, so
                        // without a floor the preview collapses to 64px.
                        .min_scrolled_height(320.0)
                        .show(ui, |ui| markdown::diff(ui, &body));
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if widgets::button(ui, "Allow once", Kind::Primary, true)
                        .on_hover_text("⌘Enter with an empty message box")
                        .clicked()
                    {
                        gate.resolve(true);
                    }
                    if kind == RequestKind::Edit {
                        if widgets::button(ui, "Accept all edits", Kind::Secondary, true)
                            .on_hover_text("Stop asking before edits in this chat")
                            .clicked()
                        {
                            self.chat.set_mode(PermissionMode::AcceptEdits);
                        }
                    } else if let Some(word) = gate.pending_command_word() {
                        let label = format!("Always allow {word}");
                        if widgets::button(ui, &label, Kind::Secondary, true)
                            .on_hover_text(format!("Never ask again before running {word}"))
                            .clicked()
                        {
                            self.always_allow(word);
                            gate.resolve(true);
                        }
                    }
                    if widgets::button(ui, "Deny", Kind::Ghost, true).clicked() {
                        gate.resolve(false);
                    }
                });
            });
    }

    fn always_allow(&mut self, word: String) {
        for chat in self.background.iter().chain([&self.chat]) {
            if let Some(engine) = &chat.engine {
                if let Ok(mut allowed) = engine.decider.allowed_commands.lock() {
                    allowed.insert(word.clone());
                }
            }
        }
        if !self.config_store.load().allowed_commands.contains(&word) {
            self.update_config(|config| config.allowed_commands.push(word));
        }
    }

    fn error_card(&mut self, ui: &mut egui::Ui) {
        let Some(error) = self.chat.error.clone() else {
            return;
        };
        let p = pal();
        let mut retry = false;
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(p.diff_del_bg)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("This reply failed").font(semibold(14.0)));
                ui.label(RichText::new(error).size(13.0).color(p.text_dim));
                ui.add_space(4.0);
                retry = widgets::button(ui, "Try again", Kind::Secondary, true).clicked();
            });
        if retry {
            self.try_again();
        }
    }
}

/// `75` seconds as `1m 15s`.
fn elapsed(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        _ => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

fn preview_frame(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    let p = pal();
    egui::Frame::new()
        .fill(p.code_bg)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(4, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn summary_card(ui: &mut egui::Ui, summary: &str) {
    egui::CollapsingHeader::new(
        RichText::new("Earlier messages were summarized")
            .size(13.0)
            .color(pal().text_faint),
    )
    .show(ui, |ui| markdown::render(ui, summary));
    ui.add_space(8.0);
}

/// Draw one message. `later` starts at this message and holds the results of
/// its tool calls. Returns true when the user asks to edit it.
fn show_message(
    ui: &mut egui::Ui,
    message: &Message,
    later: &[Message],
    editable: bool,
    live: bool,
) -> bool {
    match message.role {
        Role::User => return user_bubble(ui, workflow::typed_text(&message.content), editable),
        Role::Assistant => {
            if !message.content.trim().is_empty() {
                assistant_text(ui, message, live);
            }
            for call in &message.tool_calls {
                if call.name == "Todo" && (live || replaced(call, later)) {
                    continue;
                }
                let output = later
                    .iter()
                    .find(|m| m.tool_call_id.as_deref() == Some(call.id.as_str()))
                    .map(|m| m.content.as_str());
                tool_card(ui, call, output, live);
            }
        }
        // Tool output is shown inside the card of the call that made it.
        Role::Tool | Role::System => {}
    }
    false
}

/// Whether a newer checklist in the same turn makes this one out of date.
fn replaced(call: &ToolCall, later: &[Message]) -> bool {
    later
        .iter()
        .take_while(|message| message.role != Role::User)
        .flat_map(|message| &message.tool_calls)
        .filter(|other| other.name == "Todo")
        .last()
        .is_some_and(|last| last.id != call.id)
}

fn assistant_text(ui: &mut egui::Ui, message: &Message, live: bool) {
    let last = message.tool_calls.is_empty() && !live;
    let body = ui.vertical(|ui| {
        ui.set_width(ui.available_width());
        markdown::render(ui, &message.content);
        // Reserve the row so hovering never shifts the layout.
        let row = ui.available_rect_before_wrap();
        let row = row.with_max_y(row.top() + if last { 28.0 } else { 2.0 });
        ui.advance_cursor_after_rect(row);
        row
    });
    if last && ui.rect_contains_pointer(body.response.rect) {
        let mut actions = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("actions")
                .max_rect(body.inner.translate(egui::vec2(-6.0, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        widgets::copy_button(&mut actions, &message.content, "Copy reply");
    }
}

fn user_bubble(ui: &mut egui::Ui, text: &str, editable: bool) -> bool {
    let p = pal();
    let full = ui.available_width();
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        theme::regular(15.0),
        p.text,
        (full * 0.8).min(560.0) - 32.0,
    );
    job.sections[0].format.line_height = Some(22.0);
    let galley = ui.painter().layout_job(job);
    ui.add_space(10.0);
    let row = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space((full - galley.size().x - 32.0).max(0.0));
        egui::Frame::new()
            .fill(p.bubble)
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| ui.label(galley))
            .response
            .rect
    });
    let mut edit = false;
    if ui.rect_contains_pointer(row.response.rect) {
        let bubble = row.inner;
        let area = egui::Rect::from_min_max(
            egui::pos2(bubble.left() - 64.0, bubble.top()),
            egui::pos2(bubble.left() - 4.0, bubble.bottom()),
        );
        let mut actions = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("actions")
                .max_rect(area)
                .layout(Layout::right_to_left(Align::Center)),
        );
        actions.spacing_mut().item_spacing.x = 2.0;
        widgets::copy_button(&mut actions, text, "Copy message");
        if editable {
            edit = icon_button(&mut actions, Icon::Pencil, 26.0, "Edit and send again").clicked();
        }
    }
    ui.add_space(14.0);
    edit
}

/// Heading and body for an approval request. Anything unrecognised is shown
/// verbatim, so no part of what is being approved can go missing.
fn describe_approval(description: &str) -> (String, String) {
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
    ("Allow this action?".into(), description.into())
}

/// Icon, past-tense action and short subject for a tool call.
fn describe_tool(name: &str, arguments: &str) -> (Icon, String, String) {
    let args: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(key).and_then(|value| value.as_str()))
            .unwrap_or_default()
            .replace('\n', " ")
    };
    match name {
        "Bash" => (Icon::Terminal, "Ran".into(), arg(&["command"])),
        "Read" => (Icon::File, "Read".into(), arg(&["path"])),
        "Write" => (Icon::Pencil, "Wrote".into(), arg(&["path"])),
        "Edit" => (Icon::Pencil, "Edited".into(), arg(&["path"])),
        "Search" => (Icon::Search, "Searched".into(), arg(&["query"])),
        "Todo" => {
            let items = parse_todo(arguments).unwrap_or_default();
            (Icon::Check, "Checklist".into(), progress(&items))
        }
        _ => (
            Icon::Terminal,
            name.to_string(),
            arg(&["description", "path", "query", "command", "url"]),
        ),
    }
}

pub(crate) fn progress(items: &[TodoItem]) -> String {
    let done = items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    format!("{done} of {} done", items.len())
}

/// Exit code and readable text from a shell result such as
/// `exit=1 stdout=... stderr=...`.
fn shell_output(raw: &str) -> Option<(i32, String)> {
    let (code, rest) = raw.strip_prefix("exit=")?.split_once(" stdout=")?;
    let (stdout, stderr) = rest.rsplit_once(" stderr=")?;
    let text = [stdout, stderr]
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Some((code.parse().ok()?, text))
}

fn failed(name: &str, output: &str) -> bool {
    output.starts_with("permission denied")
        || output.starts_with("interrupted before")
        || output.starts_with("tool error")
        || output.starts_with(&format!("{} error", name.to_lowercase()))
        || shell_output(output).is_some_and(|(code, _)| code != 0)
}

fn tool_card(ui: &mut egui::Ui, call: &ToolCall, output: Option<&str>, live: bool) {
    let p = pal();
    let state = egui::Id::new(("tool-card", &call.id));
    let mut open = ui.data(|d| d.get_temp::<bool>(state)).unwrap_or(false);
    let (icon, action, subject) = describe_tool(&call.name, &call.arguments);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("{action} {subject}"),
        )
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(state, open));
    }
    ui.painter().rect(
        rect,
        CornerRadius::same(10),
        if response.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        },
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    let bad = output.is_some_and(|output| failed(&call.name, output));
    let y = rect.center().y;
    let ink = if bad { p.err } else { p.text_dim };
    widgets::paint_icon(
        ui.painter(),
        icon,
        egui::pos2(rect.left() + 18.0, y),
        14.0,
        ink,
    );
    let action = widgets::elided(ui, &action, theme::medium(13.0), p.text, 200.0);
    let subject_x = rect.left() + 32.0 + action.size().x + 8.0;
    let subject = widgets::elided(
        ui,
        &subject,
        theme::mono(12.5),
        p.text_dim,
        rect.right() - 74.0 - subject_x,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + 32.0, y - action.size().y / 2.0),
        action,
        p.text,
    );
    ui.painter().galley(
        egui::pos2(subject_x, y - subject.size().y / 2.0),
        subject,
        p.text_dim,
    );
    if live && output.is_none() {
        widgets::busy_dot(ui, egui::pos2(rect.right() - 18.0, y));
    } else {
        if bad {
            ui.painter().text(
                egui::pos2(rect.right() - 32.0, y),
                egui::Align2::RIGHT_CENTER,
                "failed",
                theme::medium(12.0),
                p.err,
            );
        }
        let chevron = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        widgets::paint_icon(
            ui.painter(),
            chevron,
            egui::pos2(rect.right() - 18.0, y),
            14.0,
            p.text_faint,
        );
    }
    if open {
        tool_details(ui, call, output.unwrap_or_default());
    }
    ui.add_space(2.0);
}

fn tool_details(ui: &mut egui::Ui, call: &ToolCall, output: &str) {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let arg = |key: &str| args.get(key).and_then(|value| value.as_str());
    match (
        call.name.as_str(),
        arg("command"),
        arg("old_string"),
        arg("content"),
    ) {
        ("Todo", ..) => {
            let items = parse_todo(&call.arguments).unwrap_or_default();
            preview_frame(ui, |ui| checklist(ui, &items));
            return;
        }
        ("Bash", Some(command), ..) => markdown::code_block(ui, "bash", command),
        ("Edit", _, Some(old), _) => {
            let new = arg("new_string").unwrap_or_default();
            let lines = |sign: char, text: &str| -> String {
                text.lines().map(|line| format!("{sign}{line}\n")).collect()
            };
            let diff = lines('-', old) + &lines('+', new);
            preview_frame(ui, |ui| markdown::diff(ui, &diff));
        }
        ("Write", _, _, Some(content)) => {
            let language = arg("path")
                .and_then(|path| path.rsplit_once('.'))
                .map_or("text", |(_, extension)| extension);
            markdown::code_block(ui, language, content);
        }
        ("Read" | "Search", ..) => {}
        _ => {
            let pretty = serde_json::to_string_pretty(&args).unwrap_or_default();
            markdown::code_block(ui, "json", &pretty);
        }
    }
    let (label, text) = match shell_output(output) {
        Some((0, text)) => ("output".to_string(), text),
        Some((code, text)) => (format!("exit code {code}"), text),
        None => ("output".to_string(), output.to_string()),
    };
    // Laying out a huge log every frame would stall the window.
    const MAX_SHOWN: usize = 12_000;
    let text = match text.char_indices().nth(MAX_SHOWN) {
        Some((cut, _)) => format!("{}\n... (more output not shown)", &text[..cut]),
        None => text,
    };
    if !text.trim().is_empty() {
        markdown::code_block(ui, &label, &text);
    }
}

pub(crate) fn checklist(ui: &mut egui::Ui, items: &[TodoItem]) {
    let p = pal();
    ui.spacing_mut().item_spacing.y = 3.0;
    for item in items {
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let (mark, _) = ui.allocate_exact_size(egui::vec2(16.0, 20.0), egui::Sense::hover());
            let (ink, font) = match item.status {
                TodoStatus::Completed => {
                    widgets::paint_icon(ui.painter(), Icon::Check, mark.center(), 14.0, p.ok);
                    (p.text_faint, theme::regular(13.5))
                }
                TodoStatus::InProgress => {
                    ui.painter().circle_filled(mark.center(), 3.5, p.accent);
                    (p.text, theme::medium(13.5))
                }
                TodoStatus::Pending => {
                    ui.painter()
                        .circle_stroke(mark.center(), 4.5, Stroke::new(1.2, p.text_faint));
                    (p.text_dim, theme::regular(13.5))
                }
            };
            let width = ui.available_width() - 8.0;
            ui.label(widgets::elided(ui, &item.text, font, ink, width))
                .on_hover_text(&item.text);
        });
    }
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
    }
}
