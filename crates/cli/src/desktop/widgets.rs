//! Custom-painted controls. Icons are vector strokes, so none of them depend
//! on a glyph being present in a font.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense,
    Shape, Stroke, StrokeKind, Ui, WidgetInfo, WidgetType,
};

use super::theme::{medium, pal, regular};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Sliders,
    ArrowUp,
    Stop,
    Sun,
    Moon,
    Folder,
    ChevronDown,
    ChevronRight,
    Copy,
    Check,
    Close,
    Terminal,
    File,
    Search,
    Pencil,
    Sidebar,
    More,
    Diff,
    Shield,
}

/// Paint `icon` centred on `center`, designed on a 16×16 grid.
pub fn paint_icon(painter: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let k = size / 16.0;
    let at = |x: f32, y: f32| center + vec2(x - 8.0, y - 8.0) * k;
    let stroke = Stroke::new(1.5 * k.max(0.8), color);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(
            points.iter().map(|(x, y)| at(*x, *y)).collect(),
            stroke,
        ));
    };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32, r: u8| {
        painter.rect_stroke(
            Rect::from_min_max(at(x0, y0), at(x1, y1)),
            CornerRadius::same(r),
            stroke,
            StrokeKind::Middle,
        );
    };
    match icon {
        Icon::Plus => {
            line(&[(8.0, 3.0), (8.0, 13.0)]);
            line(&[(3.0, 8.0), (13.0, 8.0)]);
        }
        Icon::Sliders => {
            line(&[(2.0, 5.0), (8.0, 5.0)]);
            line(&[(12.0, 5.0), (14.0, 5.0)]);
            painter.circle_stroke(at(10.0, 5.0), 2.0 * k, stroke);
            line(&[(2.0, 11.0), (4.0, 11.0)]);
            line(&[(8.0, 11.0), (14.0, 11.0)]);
            painter.circle_stroke(at(6.0, 11.0), 2.0 * k, stroke);
        }
        Icon::ArrowUp => {
            line(&[(8.0, 13.0), (8.0, 3.2)]);
            line(&[(3.6, 7.5), (8.0, 3.0), (12.4, 7.5)]);
        }
        Icon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(center, vec2(9.0, 9.0) * k),
                CornerRadius::same(2),
                color,
            );
        }
        Icon::Sun => {
            painter.circle_stroke(center, 2.8 * k, stroke);
            for i in 0..8 {
                let dir = egui::Vec2::angled(i as f32 * std::f32::consts::TAU / 8.0);
                painter.line_segment([center + dir * 5.0 * k, center + dir * 6.8 * k], stroke);
            }
        }
        Icon::Moon => {
            // Crescent: outer arc, then back along a smaller offset circle.
            let axis = -45f32;
            let (outer, inner, offset) = (6.0 * k, 5.1 * k, 3.3 * k);
            let inner_center = center + egui::Vec2::angled(axis.to_radians()) * offset;
            let arc = |c: Pos2, r: f32, from: f32, to: f32| {
                (0..=20).map(move |i| {
                    let a = axis + from + (to - from) * i as f32 / 20.0;
                    c + egui::Vec2::angled(a.to_radians()) * r
                })
            };
            let mut points: Vec<Pos2> = arc(center, outer, 58.2, 301.8).collect();
            points.extend(arc(inner_center, inner, 268.5, 91.5));
            painter.add(Shape::closed_line(points, stroke));
        }
        Icon::Folder => {
            painter.add(Shape::closed_line(
                [
                    (2.0, 3.5),
                    (6.2, 3.5),
                    (7.8, 5.3),
                    (14.0, 5.3),
                    (14.0, 12.8),
                    (2.0, 12.8),
                ]
                .iter()
                .map(|(x, y)| at(*x, *y))
                .collect(),
                stroke,
            ));
        }
        Icon::ChevronDown => line(&[(4.5, 6.3), (8.0, 9.8), (11.5, 6.3)]),
        Icon::ChevronRight => line(&[(6.3, 4.5), (9.8, 8.0), (6.3, 11.5)]),
        Icon::Copy => {
            rect(5.5, 5.5, 13.5, 13.5, 2);
            line(&[(10.5, 2.8), (2.8, 2.8), (2.8, 10.5)]);
        }
        Icon::Check => line(&[(3.2, 8.4), (6.6, 11.6), (12.8, 4.8)]),
        Icon::Close => {
            line(&[(4.0, 4.0), (12.0, 12.0)]);
            line(&[(12.0, 4.0), (4.0, 12.0)]);
        }
        Icon::Terminal => {
            line(&[(3.0, 4.5), (6.5, 8.0), (3.0, 11.5)]);
            line(&[(8.0, 11.8), (13.0, 11.8)]);
        }
        Icon::File => {
            painter.add(Shape::closed_line(
                [
                    (3.5, 2.0),
                    (9.2, 2.0),
                    (12.5, 5.3),
                    (12.5, 14.0),
                    (3.5, 14.0),
                ]
                .iter()
                .map(|(x, y)| at(*x, *y))
                .collect(),
                stroke,
            ));
            line(&[(9.0, 2.2), (9.0, 5.6), (12.3, 5.6)]);
        }
        Icon::Search => {
            painter.circle_stroke(at(7.0, 7.0), 4.2 * k, stroke);
            line(&[(10.2, 10.2), (13.5, 13.5)]);
        }
        Icon::Pencil => {
            painter.add(Shape::closed_line(
                [
                    (2.8, 13.2),
                    (3.4, 10.3),
                    (10.8, 2.9),
                    (13.1, 5.2),
                    (5.7, 12.6),
                ]
                .iter()
                .map(|(x, y)| at(*x, *y))
                .collect(),
                stroke,
            ));
        }
        Icon::Sidebar => {
            rect(2.0, 3.0, 14.0, 13.0, 2);
            line(&[(6.3, 3.0), (6.3, 13.0)]);
        }
        Icon::More => {
            for x in [3.5, 8.0, 12.5] {
                painter.circle_filled(at(x, 8.0), 1.4 * k, color);
            }
        }
        Icon::Diff => {
            line(&[(8.0, 2.5), (8.0, 9.5)]);
            line(&[(4.5, 6.0), (11.5, 6.0)]);
            line(&[(4.5, 13.0), (11.5, 13.0)]);
        }
        Icon::Shield => {
            painter.add(Shape::closed_line(
                [
                    (8.0, 1.8),
                    (13.2, 3.8),
                    (13.0, 8.4),
                    (11.2, 11.8),
                    (8.0, 14.2),
                    (4.8, 11.8),
                    (3.0, 8.4),
                    (2.8, 3.8),
                ]
                .iter()
                .map(|(x, y)| at(*x, *y))
                .collect(),
                stroke,
            ));
        }
    }
}

fn sense(enabled: bool) -> Sense {
    if enabled {
        Sense::click()
    } else {
        Sense::hover()
    }
}

fn finish(ui: &Ui, response: Response, enabled: bool, label: &str, radius: u8) -> Response {
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, label));
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(radius),
            Stroke::new(1.5, pal().accent),
            StrokeKind::Outside,
        );
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// One line of text cut with an ellipsis at `width`.
pub fn elided(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.0));
    ui.painter().layout_job(job)
}

/// A picture that opens when clicked, or `label` when it cannot be shown.
pub fn thumbnail(ui: &mut Ui, path: &str, side: f32, label: &str) -> Response {
    let id = egui::Id::new(("thumbnail", path));
    let known: Option<Option<egui::TextureHandle>> = ui.data(|data| data.get_temp(id));
    let texture = known.unwrap_or_else(|| {
        // Sharp on dense screens at the largest size used.
        let small = harxes_infra_fs::images::thumbnail(std::path::Path::new(path), 480);
        let texture = small.map(|(width, height, pixels)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &pixels);
            ui.ctx().load_texture(path, image, Default::default())
        });
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let p = pal();
    let response = match texture {
        Some(texture) => {
            let size = texture.size_vec2();
            let size = size * (side / size.max_elem().max(1.0)).min(1.0);
            let image = egui::Image::new((texture.id(), size)).corner_radius(CornerRadius::same(8));
            let response = ui.add(image.sense(Sense::click()));
            ui.painter().rect_stroke(
                response.rect,
                CornerRadius::same(8),
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            response
        }
        None => chip(ui, Some(Icon::File), label, false, true),
    };
    if response.clicked() {
        ui.ctx()
            .open_url(egui::OpenUrl::new_tab(format!("file://{path}")));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn icon_button(ui: &mut Ui, icon: Icon, size: f32, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let p = pal();
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.hover);
    }
    let ink = if response.hovered() {
        p.text
    } else {
        p.text_dim
    };
    paint_icon(ui.painter(), icon, rect.center(), 16.0, ink);
    finish(ui, response, true, label, 8).on_hover_text(label)
}

/// Copy button that shows a tick for a moment after a click.
pub fn copy_button(ui: &mut Ui, text: &str, label: &str) {
    let id = ui.next_auto_id().with("copied-at");
    let now = ui.input(|i| i.time);
    let copied = ui
        .data(|d| d.get_temp::<f64>(id))
        .is_some_and(|at| now - at < 1.5);
    let icon = if copied { Icon::Check } else { Icon::Copy };
    if icon_button(ui, icon, 26.0, if copied { "Copied" } else { label }).clicked() {
        ui.ctx().copy_text(text.to_owned());
        ui.data_mut(|d| d.insert_temp(id, now));
    }
}

/// Full-width sidebar row.
pub fn nav_row(
    ui: &mut Ui,
    icon: Option<Icon>,
    text: &str,
    selected: bool,
    enabled: bool,
) -> Response {
    let p = pal();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), sense(enabled));
    let hot = enabled && response.hovered();
    if selected || hot {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(8),
            if selected { p.selected } else { p.hover },
        );
    }
    let ink = if selected || hot { p.text } else { p.text_dim };
    let mut x = rect.left() + 10.0;
    if let Some(icon) = icon {
        paint_icon(
            ui.painter(),
            icon,
            pos2(x + 8.0, rect.center().y),
            16.0,
            ink,
        );
        x += 26.0;
    }
    let galley = elided(ui, text, regular(13.5), ink, rect.right() - 10.0 - x);
    ui.painter().galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
    finish(ui, response, enabled, text, 8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
}

pub fn button(ui: &mut Ui, text: &str, kind: Kind, enabled: bool) -> Response {
    let p = pal();
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), medium(13.0), Color32::PLACEHOLDER);
    let (rect, response) =
        ui.allocate_exact_size(vec2(galley.size().x + 28.0, 32.0), sense(enabled));
    let hot = enabled && response.hovered();
    let (fill, border, ink) = match kind {
        Kind::Primary if hot => (p.accent_hover, Color32::TRANSPARENT, p.accent_fg),
        Kind::Primary => (p.accent, Color32::TRANSPARENT, p.accent_fg),
        Kind::Secondary if hot => (p.hover, p.border_strong, p.text),
        Kind::Secondary => (Color32::TRANSPARENT, p.border, p.text),
        Kind::Ghost if hot => (p.hover, Color32::TRANSPARENT, p.text),
        Kind::Ghost => (Color32::TRANSPARENT, Color32::TRANSPARENT, p.text_dim),
    };
    let fade = if enabled { 1.0 } else { 0.45 };
    ui.painter().rect(
        rect,
        CornerRadius::same(9),
        fill.gamma_multiply(fade),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        ink.gamma_multiply(fade),
    );
    finish(ui, response, enabled, text, 9)
}

/// Compact borderless control with an optional icon and dropdown chevron.
pub fn chip(ui: &mut Ui, icon: Option<Icon>, text: &str, chevron: bool, enabled: bool) -> Response {
    let p = pal();
    // Chips share a row, so long names give way in a narrow window.
    let room = (ui.max_rect().width() * 0.28).clamp(60.0, 240.0);
    let galley = elided(ui, text, medium(12.5), Color32::PLACEHOLDER, room);
    let mut width = galley.size().x + 18.0;
    if icon.is_some() {
        width += 20.0;
    }
    if chevron {
        width += 16.0;
    }
    let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), sense(enabled));
    let hot = enabled && response.hovered();
    if hot {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.hover);
    }
    let ink = if hot { p.text } else { p.text_dim };
    let mut x = rect.left() + 9.0;
    if let Some(icon) = icon {
        paint_icon(
            ui.painter(),
            icon,
            pos2(x + 7.0, rect.center().y),
            14.0,
            ink,
        );
        x += 20.0;
    }
    ui.painter().galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
    if chevron {
        paint_icon(
            ui.painter(),
            Icon::ChevronDown,
            pos2(rect.right() - 13.0, rect.center().y),
            12.0,
            ink,
        );
    }
    finish(ui, response, enabled, text, 8)
}

/// Menu or picker row: a label, a quieter detail, and a tick when current.
pub fn menu_row(
    ui: &mut Ui,
    label: &str,
    detail: &str,
    highlighted: bool,
    ticked: bool,
) -> Response {
    let p = pal();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    if highlighted || response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.selected);
    }
    let right = rect.right() - if ticked { 30.0 } else { 10.0 };
    let y = rect.center().y;
    let title = elided(ui, label, medium(13.0), p.text, right - rect.left() - 10.0);
    let detail_x = rect.left() + 10.0 + title.size().x + 10.0;
    ui.painter().galley(
        pos2(rect.left() + 10.0, y - title.size().y / 2.0),
        title,
        p.text,
    );
    if !detail.is_empty() && right - detail_x > 24.0 {
        let detail = elided(ui, detail, regular(12.5), p.text_faint, right - detail_x);
        ui.painter().galley(
            pos2(detail_x, y - detail.size().y / 2.0),
            detail,
            p.text_faint,
        );
    }
    if ticked {
        paint_icon(
            ui.painter(),
            Icon::Check,
            pos2(rect.right() - 16.0, y),
            14.0,
            p.accent,
        );
    }
    finish(ui, response, true, label, 7)
}

pub fn menu_frame() -> egui::Frame {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(CornerRadius::same(12))
        .shadow(super::theme::shadow())
        .inner_margin(egui::Margin::same(6))
}

/// Round filled action (send / stop).
pub fn round_button(ui: &mut Ui, icon: Icon, enabled: bool, label: &str) -> Response {
    let p = pal();
    let (rect, response) = ui.allocate_exact_size(vec2(32.0, 32.0), sense(enabled));
    let (fill, ink) = match (enabled, icon) {
        (false, _) => (p.selected, p.text_faint),
        (true, Icon::Stop) => (p.text, p.bg),
        (true, _) if response.hovered() => (p.accent_hover, p.accent_fg),
        (true, _) => (p.accent, p.accent_fg),
    };
    ui.painter().circle_filled(rect.center(), 16.0, fill);
    paint_icon(ui.painter(), icon, rect.center(), 16.0, ink);
    finish(ui, response, enabled, label, 16).on_hover_text(label)
}

pub const SEGMENT_WIDTH: f32 = 72.0;

/// Segmented control; returns the index clicked, if any.
pub fn segmented(
    ui: &mut Ui,
    labels: &[&str],
    current: usize,
    width: f32,
    enabled: bool,
) -> Option<usize> {
    let p = pal();
    let size = vec2(width * labels.len() as f32 + 6.0, 32.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(10), p.sidebar);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let mut clicked = None;
    for (i, label) in labels.iter().enumerate() {
        let cell = Rect::from_min_size(
            rect.min + vec2(3.0 + width * i as f32, 3.0),
            vec2(width, 26.0),
        );
        let response = ui.interact(cell, ui.id().with(("segment", i)), sense(enabled));
        if i == current {
            ui.painter()
                .rect_filled(cell, CornerRadius::same(8), p.selected);
        }
        let ink = if i == current || (enabled && response.hovered()) {
            p.text
        } else {
            p.text_faint
        };
        ui.painter().text(
            cell.center(),
            Align2::CENTER_CENTER,
            label,
            medium(13.0),
            ink,
        );
        if finish(ui, response, enabled, label, 8).clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// One pulsing dot, for a row whose work is still running.
pub fn busy_dot(ui: &Ui, center: Pos2) {
    let wave = ((ui.input(|i| i.time) as f32 * 4.0).sin() + 1.0) / 2.0;
    ui.painter().circle_filled(
        center,
        3.0 + wave,
        pal().accent.gamma_multiply(0.4 + 0.6 * wave),
    );
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}

/// Three dots pulsing in sequence.
pub fn thinking_dots(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 20.0), Sense::hover());
    let time = ui.input(|i| i.time) as f32;
    for i in 0..3 {
        let wave = ((time * 4.5 - i as f32 * 0.7).sin() + 1.0) / 2.0;
        ui.painter().circle_filled(
            pos2(rect.left() + 4.0 + i as f32 * 8.5, rect.center().y),
            2.4 + wave * 0.6,
            pal().accent.gamma_multiply(0.35 + 0.65 * wave),
        );
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}
