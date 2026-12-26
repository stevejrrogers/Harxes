//! The conversation: messages, tool cards, live progress and approvals.

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use harxes_core_domain::domain::services::tool_protocol::{parse_todo, TodoItem, TodoStatus};
use harxes_core_domain::domain::value_objects::{Message, Role, ToolCall};

use crate::compose::{PermissionMode, RequestKind};
use crate::steps::{describe_approval, elapsed, failed, progress, replaced, shell_output};
use crate::theme::{self, pal, semibold};
use crate::views::column;
use crate::widgets::{self, icon_button, Icon, Kind};
use crate::{markdown, steps, workflow, DesktopApp};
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
                            let mut heights = Heights::load(ui, &self.chat.id);
                            let drawn = |message: &Message| {
                                !matches!(message.role, Role::Tool | Role::System)
                            };
                            for (index, message) in self.chat.transcript.iter().enumerate() {
                                if !drawn(message) {
                                    continue;
                                }
                                let later = &self.chat.transcript[index..];
                                heights.draw(ui, index, message, |ui| {
                                    let shown = ui.push_id(index, |ui| {
                                        show_message(ui, message, later, editable, false)
                                    });
                                    if shown.inner {
                                        edit = Some(index);
                                    }
                                });
                            }
                            heights.store(ui, &self.chat.id);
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
            .and_then(|engine| engine.active_tools.lock().ok().map(|active| active.clone()))
            .unwrap_or_default();
        let doing = match steps::retry_note(&running) {
            Some(note) => note,
            None if turn.compacting => "Summarizing this chat".into(),
            None if !running.is_empty() => "Working".into(),
            None if writing => "Writing".into(),
            None => "Thinking".into(),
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
                        let subject = crate::steps::allow_subject(&word);
                        let label = format!("Always allow {subject}");
                        if widgets::button(ui, &label, Kind::Secondary, true)
                            .on_hover_text(format!("Never ask again for {subject}"))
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
        let signed_out = error.contains(crate::copilot::NOT_SIGNED_IN);
        let interrupted = error == crate::chat::INTERRUPTED;
        let (title, action, fill) = match interrupted {
            true => ("This reply was interrupted", "Continue", p.code_bg),
            false => ("This reply failed", "Try again", p.diff_del_bg),
        };
        let error = match interrupted {
            true => "Its finished steps are kept.".to_string(),
            false => error,
        };
        let mut retry = false;
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(fill)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(title).font(semibold(14.0)));
                ui.label(RichText::new(error).size(13.0).color(p.text_dim));
                ui.add_space(4.0);
                if signed_out && !matches!(self.sign_in.account, Some(Some(_))) {
                    self.sign_in_panel(ui);
                    return;
                }
                retry = widgets::button(ui, action, Kind::Secondary, true).clicked();
            });
        if retry {
            self.try_again();
        }
    }
}

/// How tall each finished message was when last drawn, so that those far off
/// the screen only take up their room: laying all out is slow in a long chat.
#[derive(Clone, Default)]
struct Heights {
    width: f32,
    /// By position, with the message's length to notice a replaced one.
    known: std::sync::Arc<std::collections::HashMap<usize, (usize, f32)>>,
}

impl Heights {
    fn id(chat: &str) -> egui::Id {
        egui::Id::new(("heights", chat))
    }

    /// Takes them out, so that changing them does not copy them.
    fn load(ui: &egui::Ui, chat: &str) -> Self {
        let id = Self::id(chat);
        let kept: Option<Self> = ui.data_mut(|data| data.remove_temp(id));
        let width = ui.available_width();
        kept.filter(|kept| kept.width == width).unwrap_or(Self {
            width,
            ..Self::default()
        })
    }

    fn store(self, ui: &egui::Ui, chat: &str) {
        ui.data_mut(|data| data.insert_temp(Self::id(chat), self));
    }

    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        message: &Message,
        show: impl FnOnce(&mut egui::Ui),
    ) {
        let length = message.content.len();
        let top = ui.cursor().top();
        // A screen more on each side keeps selecting and scrolling smooth.
        let near = ui.clip_rect().expand(ui.clip_rect().height());
        if let Some((_, height)) = self.known.get(&index).filter(|(known, _)| *known == length) {
            if top + height < near.top() || top > near.bottom() {
                // Allocating adds the gap between items, which `height` has.
                let gap = ui.spacing().item_spacing.y;
                ui.allocate_space(egui::vec2(self.width, (height - gap).max(0.0)));
                return;
            }
        }
        show(ui);
        let height = ui.cursor().top() - top;
        if self.known.get(&index) != Some(&(length, height)) {
            std::sync::Arc::make_mut(&mut self.known).insert(index, (length, height));
        }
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
        Role::User => {
            if !message.images.is_empty() {
                ui.add_space(10.0);
                images(ui, message, Layout::right_to_left(Align::Min));
            }
            return user_bubble(ui, workflow::typed_text(&message.content), editable);
        }
        Role::Assistant => {
            if !message.content.trim().is_empty() {
                assistant_text(ui, message, live);
            }
            for call in &message.tool_calls {
                if call.name == "Todo" && (live || replaced(call, later)) {
                    continue;
                }
                let result = later
                    .iter()
                    .find(|m| m.tool_call_id.as_deref() == Some(call.id.as_str()));
                tool_card(ui, call, result.map(|m| m.content.as_str()), live);
                if let Some(result) = result.filter(|m| !m.images.is_empty()) {
                    ui.add_space(4.0);
                    images(ui, result, Layout::left_to_right(Align::Min));
                    ui.add_space(4.0);
                }
            }
        }
        // Tool output is shown inside the card of the call that made it.
        Role::Tool | Role::System => {}
    }
    false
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

fn images(ui: &mut egui::Ui, message: &Message, layout: Layout) {
    let height = 160.0;
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 0.0), layout, |ui| {
        ui.set_max_height(height);
        ui.spacing_mut().item_spacing.x = 8.0;
        let room = (ui.available_width() / message.images.len() as f32 - 8.0).clamp(40.0, height);
        // Laid out from the right, so the last one comes first.
        let reversed = layout.main_dir() == egui::Direction::RightToLeft;
        let count = message.images.len();
        for index in 0..count {
            let index = if reversed { count - 1 - index } else { index };
            widgets::thumbnail(ui, &message.images[index].path, room, "Image");
        }
    });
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
        "Glob" => (Icon::Search, "Found files".into(), arg(&["pattern"])),
        "Fetch" => (Icon::File, "Fetched".into(), arg(&["url"])),
        "WebSearch" => (Icon::Search, "Searched the web".into(), arg(&["query"])),
        "GenerateImage" => (Icon::Pencil, "Made an image".into(), arg(&["path"])),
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

fn tool_card(ui: &mut egui::Ui, call: &ToolCall, output: Option<&str>, live: bool) {
    let p = pal();
    let state = egui::Id::new(("tool-card", &call.id));
    let mut open = ui.data(|d| d.get_temp::<bool>(state)).unwrap_or(false);
    let bad = output.is_some_and(|output| failed(&call.name, output));
    let (icon, done, subject) = describe_tool(&call.name, &call.arguments);
    let action = match call.name.as_str() {
        _ if output.is_some() && !bad => done,
        // Nothing has changed yet, or it did not work.
        "Bash" => "Run".into(),
        "Search" => "Search".into(),
        "Glob" => "Find files".into(),
        "WebSearch" => "Search the web".into(),
        "Fetch" => "Fetch".into(),
        "GenerateImage" => "Make an image".into(),
        "Edit" | "Write" => call.name.clone(),
        _ => done,
    };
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
    let y = rect.center().y;
    let cancelled = output.and_then(steps::cancelled);
    let ink = if bad && cancelled.is_none() {
        p.err
    } else {
        p.text_dim
    };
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
                cancelled.unwrap_or("failed"),
                theme::medium(12.0),
                ink,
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
    let output = steps::shown_output(output);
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
        ("Edit", _, Some(_), _) => {
            let diff = steps::edit_diff(&call.arguments);
            preview_frame(ui, |ui| markdown::diff(ui, &diff));
        }
        ("Write", _, _, Some(content)) => {
            let language = arg("path")
                .and_then(|path| path.rsplit_once('.'))
                .map_or("text", |(_, extension)| extension);
            markdown::code_block(ui, language, content);
        }
        ("Read" | "Search" | "Glob" | "Fetch" | "WebSearch", ..) => {}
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
