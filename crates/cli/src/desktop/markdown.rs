//! Markdown and diff rendering for the desktop conversation view.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use eframe::egui::{
    self, text::LayoutJob, vec2, Color32, CornerRadius, FontId, Frame, Margin, Sense, Stroke,
    TextFormat, Ui,
};

use super::theme::{is_dark, mono, pal, regular, semibold};
use super::widgets::copy_button;
use crate::md::{inline_segments, Seg};

const BODY: f32 = 15.0;
const LINE: f32 = 24.0;

fn format(font: FontId, color: Color32, line: f32) -> TextFormat {
    TextFormat {
        font_id: font,
        color,
        line_height: Some(line),
        valign: egui::Align::Center,
        ..Default::default()
    }
}

fn inline_job(text: &str, size: f32, line: f32, color: Color32, heavy: bool) -> LayoutJob {
    let p = pal();
    let base = if heavy { semibold(size) } else { regular(size) };
    let mut job = LayoutJob::default();
    for seg in inline_segments(text) {
        match seg {
            Seg::Plain(t) => job.append(&t, 0.0, format(base.clone(), color, line)),
            Seg::Bold(t) => job.append(&t, 0.0, format(semibold(size), color, line)),
            Seg::Italic(t) => {
                let mut f = format(base.clone(), color, line);
                f.italics = true;
                job.append(&t, 0.0, f);
            }
            Seg::Code(t) => {
                let mut f = format(mono(size - 1.5), p.inline_code, line);
                // The background spans the line height; hug the glyphs instead.
                f.line_height = None;
                f.valign = egui::Align::Min;
                f.background = p.inline_code_bg;
                f.expand_bg = 2.0;
                job.append(&t, 0.0, f);
            }
        }
    }
    job
}

/// Split `text` around `[label](http…)` links.
fn split_links(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let tail = &rest[open + 1..];
        let link = tail.find("](").and_then(|mid| {
            let url = &tail[mid + 2..];
            let end = url.find(')')?;
            let web = url.starts_with("https://") || url.starts_with("http://");
            (web && !tail[..mid].contains('['))
                .then(|| (&tail[..mid], &url[..end], &url[end + 1..]))
        });
        match link {
            Some((label, url, after)) => {
                plain.push_str(&rest[..open]);
                if !plain.is_empty() {
                    out.push((std::mem::take(&mut plain), None));
                }
                out.push((label.to_owned(), Some(url.to_owned())));
                rest = after;
            }
            None => {
                plain.push_str(&rest[..=open]);
                rest = tail;
            }
        }
    }
    plain.push_str(rest);
    if !plain.is_empty() {
        out.push((plain, None));
    }
    out
}

/// One wrapped line of inline markdown. Links live in the same layout as the
/// surrounding text so they share its baseline; clicks are mapped back to them.
fn text_line(ui: &mut Ui, text: &str, color: Color32) {
    let mut job = LayoutJob::default();
    let mut links: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (part, url) in split_links(text) {
        let ink = if url.is_some() { pal().accent } else { color };
        let start = job.text.chars().count();
        let piece = inline_job(&part, BODY, LINE, ink, false);
        for section in &piece.sections {
            let slice = &piece.text[section.byte_range.clone()];
            job.append(slice, 0.0, section.format.clone());
        }
        if let Some(url) = url {
            links.push((start..job.text.chars().count(), url));
        }
    }
    if links.is_empty() {
        ui.label(job);
        return;
    }
    job.wrap.max_width = ui.available_width();
    let galley = ui.painter().layout_job(job);
    let response = ui.add(egui::Label::new(galley.clone()).sense(Sense::click()));
    let hit = response.hover_pos().and_then(|pos| {
        let index = galley.cursor_from_pos(pos - response.rect.min).index;
        links.iter().find(|(range, _)| range.contains(&index))
    });
    if let Some((_, url)) = hit {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        response.on_hover_text(url);
    }
}

/// `(indent, marker, body)` when `line` is a list item.
fn list_item(line: &str) -> Option<(usize, String, &str)> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    for bullet in ["- ", "* ", "+ "] {
        if let Some(body) = trimmed.strip_prefix(bullet) {
            return Some((indent, String::new(), body));
        }
    }
    let dot = trimmed.find(". ")?;
    ((1..=3).contains(&dot) && trimmed[..dot].bytes().all(|b| b.is_ascii_digit()))
        .then(|| (indent, trimmed[..=dot].to_owned(), &trimmed[dot + 2..]))
}

pub fn render(ui: &mut Ui, text: &str) {
    let p = pal();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let mut code = String::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                code.push_str(l);
                code.push('\n');
            }
            code_block(ui, rest.trim(), code.trim_end_matches('\n'));
            continue;
        }
        if trimmed.starts_with('|') {
            let mut rows = vec![trimmed];
            while let Some(next) = lines.next_if(|l| l.trim_start().starts_with('|')) {
                rows.push(next.trim());
            }
            table(ui, &rows);
            continue;
        }
        if trimmed.is_empty() {
            ui.add_space(4.0);
            continue;
        }
        if trimmed.len() >= 3 && ["-", "*", "_"].iter().any(|c| trimmed.replace(c, "").is_empty()) {
            ui.add_space(6.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(rect, 0.0, p.border);
            ui.add_space(6.0);
            continue;
        }
        let level = trimmed.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&level) && trimmed[level..].starts_with(' ') {
            let size = [22.0, 18.5, 16.5][level.min(3) - 1];
            ui.add_space(8.0);
            ui.label(inline_job(
                trimmed[level..].trim(),
                size,
                size * 1.4,
                p.text,
                true,
            ));
            continue;
        }
        if let Some((indent, marker, body)) = list_item(line) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space((indent / 2) as f32 * 20.0);
                let (rect, _) = ui.allocate_exact_size(vec2(24.0, LINE), Sense::hover());
                if marker.is_empty() {
                    ui.painter().circle_filled(
                        egui::pos2(rect.left() + 8.0, rect.center().y - 2.0),
                        2.4,
                        p.text_faint,
                    );
                } else {
                    ui.painter().text(
                        rect.left_center() - vec2(0.0, 2.0),
                        egui::Align2::LEFT_CENTER,
                        marker,
                        regular(BODY),
                        p.text_dim,
                    );
                }
                ui.vertical(|ui| text_line(ui, body, p.text));
            });
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix('>') {
            let quoted = ui.horizontal_top(|ui| {
                ui.add_space(8.0);
                ui.vertical(|ui| text_line(ui, quote.trim_start(), p.text_dim));
            });
            let r = quoted.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(r.min, vec2(3.0, r.height())),
                CornerRadius::same(2),
                p.border_strong,
            );
            continue;
        }
        text_line(ui, trimmed, p.text);
    }
}

fn table(ui: &mut Ui, rows: &[&str]) {
    let p = pal();
    let cells = |row: &str| -> Vec<String> {
        row.trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_owned())
            .collect()
    };
    let is_rule =
        |row: &[String]| row.iter().all(|c| !c.is_empty() && c.bytes().all(|b| b"-:".contains(&b)));
    let id = ui.next_auto_id();
    ui.add_space(4.0);
    Frame::new()
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt(id.with("scroll"))
                .show(ui, |ui| {
                    egui::Grid::new(id.with("grid"))
                        .spacing(vec2(28.0, 8.0))
                        .show(ui, |ui| {
                            let rows = rows.iter().map(|r| cells(r)).filter(|r| !is_rule(r));
                            for (i, row) in rows.enumerate() {
                                for cell in row {
                                    let color = if i == 0 { p.text } else { p.text_dim };
                                    ui.label(inline_job(&cell, 13.5, 20.0, color, i == 0));
                                }
                                ui.end_row();
                            }
                        });
                });
        });
    ui.add_space(4.0);
}

pub fn code_block(ui: &mut Ui, lang: &str, code: &str) {
    let p = pal();
    let id = ui.next_auto_id();
    ui.add_space(4.0);
    Frame::new()
        .fill(p.code_bg)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin {
            left: 14,
            right: 8,
            top: 6,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if lang.is_empty() { "text" } else { lang })
                        .size(12.0)
                        .color(p.text_faint),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy_button(ui, code, "Copy code");
                });
            });
            egui::ScrollArea::horizontal()
                .id_salt(id.with("code"))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(highlight(lang, code)).extend());
                });
        });
    ui.add_space(4.0);
}

/// Syntax-coloured layout, cached because the view is laid out every frame.
fn highlight(lang: &str, code: &str) -> LayoutJob {
    type Cache = HashMap<(bool, String, String), LayoutJob>;
    thread_local! {
        static CACHE: RefCell<Cache> = RefCell::new(HashMap::new());
    }
    let key = (is_dark(), lang.to_owned(), code.to_owned());
    if let Some(job) = CACHE.with_borrow(|c| c.get(&key).cloned()) {
        return job;
    }
    let job = highlight_uncached(lang, code);
    CACHE.with_borrow_mut(|c| {
        // Streaming adds one entry per delta; drop everything now and then.
        if c.len() > 128 {
            c.clear();
        }
        c.insert(key, job.clone());
    });
    job
}

fn highlight_uncached(lang: &str, code: &str) -> LayoutJob {
    use syntect::{easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet};
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let syntaxes = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let themes = THEMES.get_or_init(ThemeSet::load_defaults);
    let theme = &themes.themes[if is_dark() {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    }];
    let mut job = LayoutJob::default();
    let syntax = syntaxes.find_syntax_by_token(lang);
    let mut painter = syntax.map(|syntax| HighlightLines::new(syntax, theme));
    for line in code.split_inclusive('\n') {
        match painter
            .as_mut()
            .and_then(|h| h.highlight_line(line, syntaxes).ok())
        {
            Some(spans) => {
                for (style, text) in spans {
                    let c = style.foreground;
                    let color = Color32::from_rgb(c.r, c.g, c.b);
                    job.append(text, 0.0, format(mono(13.0), color, 20.0));
                }
            }
            None => job.append(line, 0.0, format(mono(13.0), pal().text, 20.0)),
        }
    }
    job
}

/// Diff hunks with tinted added/removed rows; other text renders plainly.
pub fn diff(ui: &mut Ui, text: &str) {
    let p = pal();
    ui.spacing_mut().item_spacing.y = 0.0;
    for line in text.lines() {
        let (ink, fill) = if line.starts_with('+') {
            (p.diff_add, p.diff_add_bg)
        } else if line.starts_with('-') {
            (p.diff_del, p.diff_del_bg)
        } else if line.starts_with("@@") {
            (p.text_faint, Color32::TRANSPARENT)
        } else {
            (p.text_dim, Color32::TRANSPARENT)
        };
        Frame::new()
            .fill(fill)
            .inner_margin(Margin::symmetric(8, 1))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut job = LayoutJob::default();
                job.append(line, 0.0, format(mono(12.5), ink, 19.0));
                ui.label(job);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::{list_item, split_links};

    #[test]
    fn links_are_split_and_non_web_targets_stay_text() {
        assert_eq!(
            split_links("see [docs](https://a.b/c) now"),
            vec![
                ("see ".into(), None),
                ("docs".into(), Some("https://a.b/c".into())),
                (" now".into(), None),
            ]
        );
        for raw in ["a[0] = [x](file:///etc/passwd)", "tiếng Việt [chưa đóng"] {
            assert_eq!(split_links(raw), vec![(raw.to_string(), None)]);
        }
    }

    #[test]
    fn list_items_keep_indent_and_number() {
        assert_eq!(list_item("  - x"), Some((2, String::new(), "x")));
        assert_eq!(list_item("12. y"), Some((0, "12.".into(), "y")));
        assert_eq!(list_item("Điểm 1. y"), None);
    }
}
