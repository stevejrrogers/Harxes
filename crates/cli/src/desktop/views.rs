//! Window chrome: sidebar, header, composer, change review and notices.

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, PopupCloseBehavior, RichText, Stroke,
};
use harxes_core_domain::domain::services::tool_protocol::TodoStatus;

use crate::compose::PermissionMode;
use crate::theme::{self, pal, semibold};
use crate::widgets::{self, icon_button, nav_row, Icon, Kind};
use crate::{age_group, markdown, steps, transcript, unix_seconds, workflow};
use crate::{DesktopApp, Models, Suggestion};

const HEADER_HEIGHT: f32 = 52.0;
const COLUMN_WIDTH: f32 = 740.0;

impl DesktopApp {
    pub(crate) fn render_sidebar(&mut self, ctx: &egui::Context) {
        if !self.sidebar_open {
            return;
        }
        egui::SidePanel::left("sessions")
            .exact_width(252.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal().sidebar)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ctx, |ui| {
                let strip = ui
                    .max_rect()
                    .with_max_y(ui.max_rect().top() + HEADER_HEIGHT);
                window_drag_area(ui, strip, "sidebar-drag");
                ui.allocate_ui_with_layout(
                    strip.size(),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.set_min_height(HEADER_HEIGHT);
                        if icon_button(ui, Icon::Sidebar, 30.0, "Hide sidebar (⌘B)").clicked() {
                            self.sidebar_open = false;
                        }
                    },
                );
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Harxes")
                            .font(theme::display(22.0))
                            .color(pal().text),
                    );
                });
                ui.add_space(12.0);
                if nav_row(ui, Some(Icon::Plus), "New chat", false, true)
                    .on_hover_text("⌘K")
                    .clicked()
                {
                    self.start_new_session();
                }
                if nav_row(ui, Some(Icon::Sliders), "Settings", false, true).clicked() {
                    self.open_settings();
                }
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.session_filter)
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(10, 7))
                        .font(theme::regular(13.0))
                        .hint_text(RichText::new("Search chats").color(pal().text_faint)),
                );
                ui.add_space(4.0);
                self.session_list(ui);
            });
    }

    fn session_list(&mut self, ui: &mut egui::Ui) {
        let needle = self.session_filter.trim().to_lowercase();
        let sessions: Vec<(String, String)> = self
            .sessions
            .iter()
            .filter(|session| needle.is_empty() || session.text.contains(&needle))
            .map(|session| (session.id.clone(), session.title.clone()))
            .collect();
        let now = unix_seconds();
        let mut group = "";
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if sessions.is_empty() && !needle.is_empty() {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No chats found").color(pal().text_faint));
                    });
                }
                for (id, title) in sessions {
                    let label = age_group(&id, now);
                    if label != group {
                        group = label;
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(label)
                                    .font(theme::medium(12.0))
                                    .color(pal().text_faint),
                            );
                        });
                        ui.add_space(2.0);
                    }
                    if self
                        .renaming
                        .as_ref()
                        .is_some_and(|(renaming, _)| *renaming == id)
                    {
                        self.rename_field(ui);
                    } else {
                        self.session_row(ui, &id, &title);
                    }
                }
                ui.add_space(12.0);
            });
    }

    fn rename_field(&mut self, ui: &mut egui::Ui) {
        let Some((id, mut title)) = self.renaming.take() else {
            return;
        };
        let edit = ui.add(
            egui::TextEdit::singleline(&mut title)
                .id(egui::Id::new("rename-chat"))
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 8))
                .font(theme::regular(13.5)),
        );
        let (enter, escape) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if enter {
            self.rename_session(&id, &title);
            self.focus_composer = true;
        } else if escape || edit.clicked_elsewhere() {
            self.focus_composer = true;
        } else {
            edit.request_focus();
            self.renaming = Some((id, title));
        }
    }

    fn session_row(&mut self, ui: &mut egui::Ui, id: &str, title: &str) {
        let p = pal();
        let running = std::iter::once(&self.chat)
            .chain(&self.background)
            .find(|chat| chat.id == id && chat.busy());
        let waiting = running.is_some_and(|chat| chat.waiting_for_approval());
        let running = running.is_some();
        let row = nav_row(ui, None, title, id == self.chat.id, true);

        // The row's trailing slot: a menu while hovered, its state otherwise.
        let slot = egui::Rect::from_center_size(
            egui::pos2(row.rect.right() - 17.0, row.rect.center().y),
            egui::vec2(26.0, 26.0),
        );
        let menu_id = egui::Id::new(("chat-menu", id));
        let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
        let hovered = ui.rect_contains_pointer(row.rect);
        let backdrop = |ui: &egui::Ui| {
            let fill = match (id == self.chat.id, hovered) {
                (true, _) => p.selected,
                (_, true) => p.hover,
                _ => p.sidebar,
            };
            ui.painter().rect_filled(slot, CornerRadius::same(6), fill);
        };
        if hovered || menu_open {
            backdrop(ui);
            let more = ui
                .interact(slot, menu_id.with("button"), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let ink = if more.hovered() { p.text } else { p.text_dim };
            widgets::paint_icon(ui.painter(), Icon::More, slot.center(), 16.0, ink);
            egui::Popup::menu(&more)
                .id(menu_id)
                .frame(widgets::menu_frame())
                .width(150.0)
                .show(|ui| {
                    if widgets::menu_row(ui, "Rename", "", false, false).clicked() {
                        self.renaming = Some((id.to_string(), title.to_string()));
                    }
                    if widgets::menu_row(ui, "Delete", "", false, false).clicked() {
                        self.delete_session(id);
                    }
                });
            if more.clicked() {
                return;
            }
        } else if waiting {
            backdrop(ui);
            ui.painter().circle_filled(slot.center(), 4.0, p.warn);
        } else if running {
            backdrop(ui);
            widgets::busy_dot(ui, slot.center());
        } else if self.unread.contains(id) {
            backdrop(ui);
            ui.painter().circle_filled(slot.center(), 4.0, p.accent);
        }
        if row.clicked() {
            self.open_session(id);
        }
    }

    pub(crate) fn render_header(&mut self, ctx: &egui::Context) {
        let mut next_mode = None;
        let mut rename = None;
        egui::TopBottomPanel::top("header")
            .exact_height(HEADER_HEIGHT)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(14, 0)),
            )
            .show(ctx, |ui| {
                let bar = ui.max_rect();
                window_drag_area(ui, bar, "header-drag");
                let segment = egui::vec2(widgets::SEGMENT_WIDTH * 2.0 + 6.0, 32.0);
                let middle = egui::Rect::from_center_size(bar.center(), segment);

                let mut left = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar.with_max_x(middle.left() - 16.0))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                if !self.sidebar_open {
                    // Clear the macOS traffic lights.
                    left.add_space(if cfg!(target_os = "macos") { 66.0 } else { 0.0 });
                    if icon_button(&mut left, Icon::Sidebar, 30.0, "Show sidebar (⌘B)").clicked()
                    {
                        self.sidebar_open = true;
                    }
                }
                if let Some(title) = self.title(&self.chat.id) {
                    let width = left.available_width();
                    let galley =
                        widgets::elided(&left, title, theme::semibold(14.0), pal().text, width);
                    let label = left
                        .add(egui::Label::new(galley).sense(egui::Sense::click()))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(format!("{title}\nClick to rename"));
                    if label.clicked() {
                        rename = Some(title.to_string());
                    }
                }

                let mut center = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(middle)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                next_mode = widgets::segmented(
                    &mut center,
                    &["Chat", "Code"],
                    usize::from(self.chat.coding),
                    widgets::SEGMENT_WIDTH,
                    !self.chat.busy(),
                )
                .map(|index| index == 1);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (icon, label) = if self.dark {
                        (Icon::Sun, "Use light theme")
                    } else {
                        (Icon::Moon, "Use dark theme")
                    };
                    if icon_button(ui, icon, 30.0, label).clicked() {
                        self.toggle_theme();
                    }
                    if self.chat.project().is_some() {
                        let changes = self.changes.as_deref().unwrap_or_default();
                        let added: usize = changes.iter().map(|change| change.added).sum();
                        let removed: usize = changes.iter().map(|change| change.removed).sum();
                        let label = if changes.is_empty() {
                            "Changes".to_string()
                        } else {
                            format!("+{added} \u{2212}{removed}")
                        };
                        if widgets::chip(ui, Some(Icon::Diff), &label, false, true)
                            .on_hover_text("Review uncommitted changes (⌘D)")
                            .clicked()
                        {
                            self.changes_open = !self.changes_open;
                            self.refresh_project();
                        }
                    }
                });
            });
        if let Some(title) = rename {
            self.sidebar_open = true;
            self.renaming = Some((self.chat.id.clone(), title));
        }
        if let Some(coding) = next_mode {
            self.set_coding(coding);
        }
    }

    /// Uncommitted changes in the project, file by file.
    pub(crate) fn render_changes(&mut self, ctx: &egui::Context) {
        if !self.changes_open || self.chat.project().is_none() {
            return;
        }
        let p = pal();
        let room = ctx.content_rect().width() - if self.sidebar_open { 252.0 } else { 0.0 };
        let mut close = false;
        let mut revert = false;
        let mut commit = false;
        egui::SidePanel::right("changes")
            .default_width((room * 0.45).clamp(280.0, 460.0))
            .width_range(280.0..=(room - 320.0).max(281.0))
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p.sidebar).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 0,
                bottom: 12,
            }))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(HEADER_HEIGHT);
                    ui.label(RichText::new("Changes").font(semibold(15.0)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = icon_button(ui, Icon::Close, 28.0, "Close (⌘D)").clicked();
                    });
                });
                let idle = !self.chat.busy();
                let changes = self.changes.as_deref();
                ui.horizontal(|ui| {
                    let dirty = idle && changes.is_some_and(|changes| !changes.is_empty());
                    commit = widgets::button(ui, "Commit", Kind::Secondary, dirty)
                        .on_hover_text("Ask Harxes to commit these changes")
                        .clicked();
                    revert = widgets::button(ui, "Undo last edit", Kind::Ghost, idle)
                        .on_hover_text("Restore the file the agent changed last")
                        .clicked();
                });
                ui.add_space(6.0);
                let empty = match changes {
                    None => Some(
                        "This folder is not a git repository, so there is nothing to compare with.",
                    ),
                    Some([]) => Some("No uncommitted changes."),
                    _ => None,
                };
                if let Some(text) = empty {
                    ui.label(RichText::new(text).size(13.0).color(p.text_faint));
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for change in changes.unwrap_or_default() {
                            change_card(ui, change);
                        }
                    });
            });
        if close {
            self.changes_open = false;
        }
        if revert {
            self.revert_file();
        }
        if commit {
            self.chat.input =
                "Review the uncommitted changes and commit them with a clear message.".into();
            self.focus_composer = true;
            self.cursor_to_end = true;
        }
    }

    /// The input card. Drawn mid-page in an empty chat, docked otherwise.
    pub(crate) fn composer(&mut self, ui: &mut egui::Ui, rows: usize) {
        self.queued_messages(ui);
        let p = pal();
        let input_id = egui::Id::new("composer-input");
        let focused = ui.memory(|memory| memory.has_focus(input_id));
        let mut choose_workspace = false;
        let mut add_image = false;
        let card = egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(
                1.0,
                if focused { p.border_strong } else { p.border },
            ))
            .corner_radius(CornerRadius::same(18))
            .shadow(theme::shadow())
            .inner_margin(Margin {
                left: 16,
                right: 10,
                top: 14,
                bottom: 10,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.attached_images(ui);
                egui::ScrollArea::vertical()
                    .id_salt("composer-scroll")
                    .max_height(200.0)
                    .min_scrolled_height(200.0)
                    .show(ui, |ui| self.input_field(ui, input_id, rows, focused));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    add_image = widgets::icon_button(ui, Icon::Plus, 28.0, "Add images").clicked();
                    if self.chat.coding {
                        let (name, path) = match self.chat.workspace.as_deref() {
                            Some(path) => (
                                path.file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string()),
                                path.display().to_string(),
                            ),
                            None => ("Choose folder".into(), "No folder selected".into()),
                        };
                        let idle = !self.chat.busy();
                        choose_workspace = widgets::chip(ui, Some(Icon::Folder), &name, true, idle)
                            .on_hover_text(path)
                            .clicked();
                        self.mode_menu(ui);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let typed = !self.chat.input.trim().is_empty();
                        if self.chat.busy() && !typed {
                            if widgets::round_button(ui, Icon::Stop, true, "Stop (Esc)").clicked() {
                                self.stop_turn();
                            }
                        } else {
                            let label = if self.chat.busy() {
                                "Send next (Enter)"
                            } else {
                                "Send (Enter)"
                            };
                            let ready = typed && self.startup_error.is_none();
                            if widgets::round_button(ui, Icon::ArrowUp, ready, label).clicked() {
                                self.pending_send = true;
                            }
                        }
                        ui.add_space(4.0);
                        self.model_menu(ui);
                        self.usage_label(ui);
                    });
                });
            })
            .response
            .rect;
        if self.picker_open() {
            self.show_picker(ui.ctx(), card);
        }
        if choose_workspace {
            self.choose_workspace();
        }
        if add_image {
            let files = rfd::FileDialog::new()
                .add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp"])
                .pick_files();
            for path in files.unwrap_or_default() {
                self.attach_file(&path);
            }
        }
    }

    /// Images the text being written refers to, each removable.
    fn attached_images(&mut self, ui: &mut egui::Ui) {
        let shown: Vec<(usize, String)> = workflow::image_numbers(&self.chat.input)
            .into_iter()
            .filter_map(|number| Some((number, self.chat.images.get(&number)?.path.clone())))
            .collect();
        if shown.is_empty() {
            return;
        }
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            for (number, path) in &shown {
                let marker = workflow::image_marker(*number);
                let image = widgets::thumbnail(ui, path, 64.0, &marker);
                if ui.rect_contains_pointer(image.rect) {
                    let spot = egui::Rect::from_min_size(
                        image.rect.right_top() + egui::vec2(-22.0, 2.0),
                        egui::vec2(20.0, 20.0),
                    );
                    ui.painter().rect_filled(spot, 6.0, pal().surface);
                    let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(spot));
                    if widgets::icon_button(&mut corner, Icon::Close, 20.0, "Remove").clicked() {
                        remove = Some(marker);
                    }
                }
            }
        });
        if let Some(marker) = remove {
            let text = self.chat.input.replace(&format!("{marker} "), "");
            self.chat.input = text.replace(&marker, "");
        }
        ui.add_space(8.0);
    }

    fn input_field(&mut self, ui: &mut egui::Ui, id: egui::Id, rows: usize, focused: bool) {
        let hint = if self.chat.busy() {
            "Add a message to send next"
        } else if self.chat.coding {
            "Describe a task, @ for files, / for commands"
        } else {
            "Message Harxes"
        };
        let edit = ui.add(
            egui::TextEdit::multiline(&mut self.chat.input)
                .id(id)
                .font(theme::regular(15.0))
                .desired_width(f32::INFINITY)
                .desired_rows(rows)
                .margin(Margin::ZERO)
                .frame(false)
                // Shift+Enter is the newline; plain Enter sends.
                .return_key(Some(egui::KeyboardShortcut::new(
                    egui::Modifiers::SHIFT,
                    egui::Key::Enter,
                )))
                .hint_text(RichText::new(hint).color(pal().text_faint)),
        );
        let enter = ui.input(|i| {
            i.key_pressed(egui::Key::Enter) && !i.modifiers.shift && !i.modifiers.command
        });
        if (edit.lost_focus() || focused) && enter {
            self.pending_send = true;
            edit.request_focus();
        }
        if std::mem::take(&mut self.focus_composer) {
            edit.request_focus();
        }
        if std::mem::take(&mut self.cursor_to_end) {
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                let end = egui::text::CCursor::new(self.chat.input.chars().count());
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.store(ui.ctx(), id);
            }
        }
    }

    /// Messages waiting for the running turn, each removable.
    fn queued_messages(&mut self, ui: &mut egui::Ui) {
        let p = pal();
        let mut remove = None;
        for (index, text) in self.chat.queue.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new("Next")
                        .font(theme::medium(12.0))
                        .color(p.text_faint),
                );
                let width = ui.available_width() - 40.0;
                let line = text.replace('\n', " ");
                ui.label(widgets::elided(
                    ui,
                    &line,
                    theme::regular(13.0),
                    p.text_dim,
                    width,
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Close, 22.0, "Remove from queue").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
        if let Some(index) = remove {
            self.chat.queue.remove(index);
        }
    }

    fn mode_menu(&mut self, ui: &mut egui::Ui) {
        let mode = self.chat.mode;
        let chip = widgets::chip(ui, Some(Icon::Shield), mode.label(), true, true)
            .on_hover_text(format!("{} (Shift+Tab to switch)", mode.hint()));
        egui::Popup::menu(&chip)
            .frame(widgets::menu_frame())
            .width(350.0)
            .show(|ui| {
                for option in PermissionMode::ALL {
                    if widgets::menu_row(ui, option.label(), option.hint(), false, option == mode)
                        .clicked()
                    {
                        self.chat.set_mode(option);
                    }
                }
            });
    }

    fn model_menu(&mut self, ui: &mut egui::Ui) {
        let provider = self.chat.provider_id.clone();
        let current = self.chat.model.clone();
        let named = match self.models.get(&provider) {
            Some(Models::Ready(models)) => models.iter().find(|(id, _)| *id == current),
            _ => None,
        };
        let label = match (named, provider.as_str(), current.as_str()) {
            (Some((_, name)), ..) => name.clone(),
            (_, "copilot", "auto") => "Copilot Auto".to_string(),
            (_, _, "") => "Choose model".to_string(),
            _ => current.clone(),
        };
        let chip = widgets::chip(ui, None, &label, true, !self.chat.busy())
            .on_hover_text(format!("Provider: {provider}"));
        if chip.clicked() {
            if matches!(self.models.get(&provider), Some(Models::Failed(_))) {
                self.load_models();
            }
            self.model_input = current.clone();
        }
        let mut chosen = None;
        let mut effort = None;
        let mut settings = false;
        egui::Popup::menu(&chip)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .frame(widgets::menu_frame())
            .width(330.0)
            .show(|ui| {
                let note = |ui: &mut egui::Ui, text: &str| {
                    ui.label(RichText::new(text).size(12.5).color(pal().text_faint));
                };
                match self.models.get(&provider) {
                    Some(Models::Loading) => note(ui, "Loading models..."),
                    Some(Models::Failed(error)) => note(ui, error),
                    Some(Models::Ready(models)) if !models.is_empty() => {
                        egui::ScrollArea::vertical()
                            .max_height(300.0)
                            .show(ui, |ui| {
                                for (id, name) in models {
                                    if widgets::menu_row(ui, name, "", false, *id == current)
                                        .clicked()
                                    {
                                        chosen = Some(id.clone());
                                    }
                                }
                            });
                    }
                    _ => {
                        note(ui, "Model ID, then Enter");
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut self.model_input)
                                .desired_width(f32::INFINITY)
                                .margin(Margin::symmetric(10, 7)),
                        );
                        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            chosen = Some(self.model_input.trim().to_string());
                        }
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    note(ui, "Effort");
                });
                let levels = harxes_core_domain::ports::EFFORT_LEVELS;
                let names: Vec<&str> = ["auto"].into_iter().chain(levels).collect();
                let saved = self.config.reasoning_effort.as_deref();
                let on = saved.and_then(|saved| levels.iter().position(|level| *level == saved));
                let width = (ui.available_width() - 6.0) / names.len() as f32;
                let picked = widgets::segmented(ui, &names, on.map_or(0, |on| on + 1), width, true);
                effort = picked.map(|index| index.checked_sub(1).map(|i| levels[i].to_string()));
                ui.add_space(4.0);
                ui.separator();
                settings = widgets::menu_row(ui, "Change provider...", "", false, false).clicked();
                if settings || chosen.is_some() {
                    ui.close();
                }
            });
        if let Some(level) = effort {
            self.update_config(|config| config.reasoning_effort = level);
            self.reconnect();
        }
        if let Some(model) = chosen.filter(|model| !model.is_empty()) {
            self.set_model(&model);
            self.focus_composer = true;
        }
        if settings {
            self.open_settings();
        }
    }

    fn show_picker(&mut self, ctx: &egui::Context, card: egui::Rect) {
        // Above the composer when there is room, which there is once docked.
        let above = card.top() > 340.0;
        let (pivot, y) = if above {
            (egui::Align2::LEFT_BOTTOM, card.top() - 6.0)
        } else {
            (egui::Align2::LEFT_TOP, card.bottom() + 6.0)
        };
        let mut accepted = None;
        egui::Area::new(egui::Id::new("composer-picker"))
            .order(egui::Order::Foreground)
            .pivot(pivot)
            .fixed_pos(egui::pos2(card.left(), y))
            .show(ctx, |ui| {
                widgets::menu_frame().show(ui, |ui| {
                    ui.set_width(card.width().min(520.0));
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let moved = ctx.input(|i| {
                        i.pointer.delta() == egui::Vec2::ZERO && self.picker.items.len() > 8
                    });
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            for (index, item) in self.picker.items.iter().enumerate() {
                                let (label, detail) = match item {
                                    Suggestion::Command(name, about, _) => {
                                        (format!("/{name}"), about.as_str())
                                    }
                                    Suggestion::File(path) => match path.rsplit_once('/') {
                                        Some((folder, name)) => (name.to_string(), folder),
                                        None => (path.clone(), ""),
                                    },
                                };
                                let selected = index == self.picker.selected;
                                let row = widgets::menu_row(ui, &label, detail, selected, false);
                                if selected && moved {
                                    row.scroll_to_me(None);
                                }
                                if row.clicked() {
                                    accepted = Some(index);
                                }
                            }
                        });
                });
            });
        if let Some(index) = accepted {
            self.accept_suggestion(index);
        }
    }

    /// Context use, and cost where the provider bills by token.
    fn usage_label(&self, ui: &mut egui::Ui) {
        let input: u64 = self.chat.usage.iter().map(|turn| turn.1).sum();
        let output: u64 = self.chat.usage.iter().map(|turn| turn.2).sum();
        let cost = self.chat.cost_usd();
        let percent = self.chat.context_percent();
        let mut parts = Vec::new();
        if percent > 0 {
            parts.push(format!("{percent}% context"));
        }
        if !self.chat.on_plan() && input + output > 0 {
            parts.push(format!("${cost:.2}"));
        }
        if parts.is_empty() {
            return;
        }
        let p = pal();
        let color = match percent {
            85.. => p.err,
            60.. => p.warn,
            _ => p.text_faint,
        };
        let text = parts.join(" · ");
        let label = widgets::elided(ui, &text, theme::regular(12.0), color, f32::INFINITY);
        if label.size().x + 6.0 > ui.available_width() {
            return;
        }
        ui.label(label).on_hover_text(format!(
            "{input} tokens in, {output} out in this chat. /compact frees up context."
        ));
    }

    /// The agent's checklist, pinned while there is work left on it.
    fn pinned_checklist(&self, ui: &mut egui::Ui) {
        let live = self
            .chat
            .engine
            .as_ref()
            .and_then(|engine| engine.live.lock().ok())
            .map(|live| live.messages.clone())
            .unwrap_or_default();
        let items = workflow::current_todo(self.chat.transcript.iter().chain(&live));
        let done = items
            .iter()
            .all(|item| item.status == TodoStatus::Completed);
        // An approval needs the room more than the checklist does.
        if done || !self.chat.busy() || self.chat.waiting_for_approval() {
            return;
        }
        let p = pal();
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(10, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(steps::progress(&items))
                            .font(theme::medium(12.0))
                            .color(p.text_faint),
                    );
                });
                egui::ScrollArea::vertical()
                    .id_salt("checklist")
                    .max_height(150.0)
                    .min_scrolled_height(150.0)
                    .show(ui, |ui| transcript::checklist(ui, &items));
            });
        ui.add_space(8.0);
    }

    pub(crate) fn render_composer(&mut self, ctx: &egui::Context) {
        if self.chat.is_empty() {
            return;
        }
        egui::TopBottomPanel::bottom("composer")
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(pal().bg).inner_margin(Margin {
                left: 0,
                right: 0,
                top: 4,
                bottom: 14,
            }))
            .show(ctx, |ui| {
                column(ui, |ui| {
                    self.pinned_checklist(ui);
                    self.composer(ui, 1);
                    if self.chat.coding && self.chat.mode == PermissionMode::Auto {
                        ui.add_space(2.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(
                                    "Commands run without asking and are not limited to this folder.",
                                )
                                .size(11.5)
                                .color(pal().warn),
                            );
                        });
                    }
                });
            });
    }

    pub(crate) fn render_welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space((ui.available_height() * 0.27).max(24.0));
        column(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(if self.chat.coding {
                        "What should we build?"
                    } else {
                        "How can I help?"
                    })
                    .font(theme::display(36.0))
                    .color(pal().text),
                );
            });
            ui.add_space(20.0);
            self.composer(ui, 2);
            ui.add_space(14.0);
            if self.needs_sign_in() {
                ui.vertical_centered(|ui| {
                    ui.set_max_width(420.0);
                    self.connect_panel(ui);
                });
                return;
            }
            let ideas: [(&str, &str); 3] = if self.chat.coding {
                [
                    (
                        "Explain this project",
                        "Explain how this project is structured and where to start reading.",
                    ),
                    (
                        "Find a bug",
                        "Look for a likely bug in this project and explain how to fix it.",
                    ),
                    (
                        "Add tests",
                        "Find an important function without tests and add tests for it.",
                    ),
                ]
            } else {
                [
                    ("Explain a concept", "Explain, with an example: "),
                    ("Improve my writing", "Make this clearer and shorter:\n\n"),
                    (
                        "Compare options",
                        "Compare these options and recommend one: ",
                    ),
                ]
            };
            let width: f32 = ideas
                .iter()
                .map(|(label, _)| {
                    ui.painter()
                        .layout_no_wrap(label.to_string(), theme::medium(13.0), Color32::WHITE)
                        .size()
                        .x
                        + 28.0
                })
                .sum::<f32>()
                + 16.0;
            ui.horizontal(|ui| {
                // add_space is followed by one item gap.
                ui.add_space(((ui.available_width() - width) / 2.0 - 4.0).max(0.0));
                for (label, prompt) in ideas {
                    if widgets::button(ui, label, Kind::Secondary, true).clicked() {
                        self.chat.input = prompt.to_string();
                        self.focus_composer = true;
                        self.cursor_to_end = true;
                    }
                }
            });
        });
    }

    /// Startup errors and notices, floating under the header.
    pub(crate) fn render_notice(&mut self, ctx: &egui::Context) {
        let startup = self.startup_error.is_some();
        let offered = self.notice.as_ref().and_then(|notice| {
            Some(match notice.action.as_ref()? {
                crate::NoticeAction::Restore(_) => "Undo",
                crate::NoticeAction::Download => "Download",
            })
        });
        let text = self
            .startup_error
            .clone()
            .or_else(|| self.notice.as_ref().map(|notice| notice.text.clone()));
        let Some(text) = text else {
            return;
        };
        let p = pal();
        let mut action = false;
        let mut dismiss = false;
        egui::Area::new(egui::Id::new("notice"))
            .anchor(egui::Align2::CENTER_TOP, [0.0, HEADER_HEIGHT + 6.0])
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border_strong))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(theme::shadow())
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(560.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_max_width(400.0);
                                ui.label(RichText::new(text).size(13.5).color(p.text));
                            });
                            if startup {
                                action =
                                    widgets::button(ui, "Open settings", Kind::Secondary, true)
                                        .clicked();
                                return;
                            }
                            if let Some(offered) = offered {
                                action =
                                    widgets::button(ui, offered, Kind::Secondary, true).clicked();
                            }
                            dismiss = icon_button(ui, Icon::Close, 26.0, "Dismiss").clicked();
                        });
                    });
            });
        if action && startup {
            self.open_settings();
        } else if action {
            self.run_notice_action();
        }
        if dismiss {
            self.notice = None;
        }
    }
}

fn change_card(ui: &mut egui::Ui, change: &workflow::FileChange) {
    let p = pal();
    let state = egui::Id::new(("change", &change.path));
    let mut open = ui
        .data(|d| d.get_temp::<bool>(state))
        .unwrap_or(change.added + change.removed <= 60);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(state, open));
    }
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.hover);
    }
    let y = rect.center().y;
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    widgets::paint_icon(
        ui.painter(),
        chevron,
        egui::pos2(rect.left() + 10.0, y),
        14.0,
        p.text_faint,
    );
    let mut x = rect.right() - 6.0;
    for (count, sign, ink) in [
        (change.removed, "\u{2212}", p.diff_del),
        (change.added, "+", p.diff_add),
    ] {
        if count > 0 {
            let text = format!("{sign}{count}");
            let at = egui::pos2(x, y);
            let font = theme::medium(12.0);
            let drawn = ui
                .painter()
                .text(at, egui::Align2::RIGHT_CENTER, text, font, ink);
            x = drawn.left() - 6.0;
        }
    }
    let left = rect.left() + 22.0;
    let name = widgets::elided(
        ui,
        &change.path,
        theme::medium(13.0),
        p.text,
        x - left - 6.0,
    );
    ui.painter()
        .galley(egui::pos2(left, y - name.size().y / 2.0), name, p.text);
    if open {
        const MAX_LINES: usize = 400;
        let total = change.diff.lines().count();
        let mut shown: String = change
            .diff
            .lines()
            .take(MAX_LINES)
            .map(|line| format!("{line}\n"))
            .collect();
        if total > MAX_LINES {
            shown.push_str(&format!("... {} more lines\n", total - MAX_LINES));
        }
        if total == 0 {
            shown.push_str("No text changes to show\n");
        }
        egui::Frame::new()
            .fill(p.code_bg)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(4, 8))
            .show(ui, |ui| markdown::diff(ui, &shown));
        ui.add_space(8.0);
    }
}

/// Lay `content` out in a centred, left-aligned column.
pub(crate) fn column<R>(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let full = ui.available_width();
    let width = (full - 48.0).clamp(200.0, COLUMN_WIDTH);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(((full - width) / 2.0).floor());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_width(width);
            content(ui)
        })
        .inner
    })
    .inner
}

/// The native title bar is hidden, so empty chrome moves the window.
fn window_drag_area(ui: &egui::Ui, rect: egui::Rect, id: &str) {
    let response = ui.interact(rect, egui::Id::new(id), egui::Sense::click_and_drag());
    if response.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if response.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
}
