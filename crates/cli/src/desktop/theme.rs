//! Desktop design tokens: palette, type scale and egui style.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke,
    TextStyle,
};

/// Set once per frame from the app state so free rendering helpers follow it.
static DARK_MODE: AtomicBool = AtomicBool::new(false);

pub fn set_dark(dark: bool) {
    DARK_MODE.store(dark, Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

pub struct Pal {
    pub sidebar: Color32,
    pub bg: Color32,
    pub surface: Color32,
    pub bubble: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub code_bg: Color32,
    pub inline_code_bg: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_fg: Color32,
    pub inline_code: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub diff_add: Color32,
    pub diff_add_bg: Color32,
    pub diff_del: Color32,
    pub diff_del_bg: Color32,
}

pub fn pal() -> Pal {
    let c = Color32::from_rgb;
    if is_dark() {
        Pal {
            sidebar: c(31, 30, 29),
            bg: c(38, 38, 36),
            surface: c(48, 48, 46),
            bubble: c(54, 53, 50),
            hover: c(46, 45, 43),
            selected: c(56, 55, 52),
            code_bg: c(30, 30, 28),
            inline_code_bg: c(56, 55, 52),
            border: c(62, 61, 57),
            border_strong: c(88, 86, 80),
            text: c(242, 240, 232),
            text_dim: c(190, 187, 176),
            text_faint: c(152, 149, 139),
            accent: c(217, 119, 87),
            accent_hover: c(229, 136, 105),
            accent_fg: c(34, 20, 14),
            inline_code: c(238, 160, 134),
            ok: c(134, 194, 142),
            warn: c(226, 180, 92),
            err: c(238, 128, 116),
            diff_add: c(150, 212, 158),
            diff_add_bg: c(36, 52, 38),
            diff_del: c(242, 150, 140),
            diff_del_bg: c(64, 38, 35),
        }
    } else {
        Pal {
            sidebar: c(243, 241, 233),
            bg: c(250, 249, 245),
            surface: Color32::WHITE,
            bubble: c(238, 236, 226),
            hover: c(235, 232, 222),
            selected: c(227, 224, 212),
            code_bg: c(244, 242, 235),
            inline_code_bg: c(238, 236, 226),
            border: c(224, 221, 210),
            border_strong: c(196, 192, 178),
            text: c(31, 30, 27),
            text_dim: c(84, 82, 74),
            text_faint: c(115, 112, 102),
            accent: c(189, 88, 55),
            accent_hover: c(170, 76, 45),
            accent_fg: Color32::WHITE,
            inline_code: c(160, 60, 36),
            ok: c(50, 116, 62),
            warn: c(150, 100, 14),
            err: c(176, 52, 42),
            diff_add: c(30, 100, 46),
            diff_add_bg: c(225, 241, 224),
            diff_del: c(160, 42, 36),
            diff_del_bg: c(251, 228, 224),
        }
    }
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Inter (OFL, see assets/Inter-LICENSE.txt) for the UI. The display face is
/// the system serif where present; it is read at runtime, never bundled.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut add = |name: &str, data: FontData| {
        fonts.font_data.insert(name.into(), data.into());
    };
    add(
        "inter",
        FontData::from_static(include_bytes!("../../assets/Inter-Regular.ttf")),
    );
    add(
        "inter-medium",
        FontData::from_static(include_bytes!("../../assets/Inter-Medium.ttf")),
    );
    add(
        "inter-semibold",
        FontData::from_static(include_bytes!("../../assets/Inter-SemiBold.ttf")),
    );
    let read = |paths: &[&str]| paths.iter().find_map(|path| std::fs::read(path).ok());
    let serif = read(&["/System/Library/Fonts/NewYork.ttf"]);
    let system_mono = read(&["/System/Library/Fonts/SFNSMono.ttf"]);
    let has_serif = serif.is_some();
    let has_mono = system_mono.is_some();
    if let Some(bytes) = serif {
        add("display-serif", FontData::from_owned(bytes));
    }
    if let Some(bytes) = system_mono {
        add("system-mono", FontData::from_owned(bytes));
    }

    let stack = |first: &str| -> Vec<String> {
        let mut names = vec![first.to_string()];
        if first != "inter" {
            names.push("inter".into());
        }
        names.extend(fallback.iter().cloned());
        names
    };
    fonts
        .families
        .insert(FontFamily::Proportional, stack("inter"));
    fonts
        .families
        .insert(FontFamily::Name("medium".into()), stack("inter-medium"));
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), stack("inter-semibold"));
    fonts.families.insert(
        FontFamily::Name("display".into()),
        stack(if has_serif {
            "display-serif"
        } else {
            "inter-semibold"
        }),
    );
    let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
    if has_mono {
        monospace.insert(0, "system-mono".into());
    }
    monospace.push("inter".into());
    ctx.set_fonts(fonts);
}

pub fn shadow() -> Shadow {
    Shadow {
        offset: [0, 4],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(if is_dark() { 70 } else { 18 }),
    }
}

/// Apply the palette to stock egui widgets (text fields, combo boxes, menus).
pub fn apply(ctx: &egui::Context) {
    let p = pal();
    let mut v = if is_dark() {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(16);
    v.window_shadow = shadow();
    v.popup_shadow = shadow();
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = p.bg;
    v.text_edit_bg_color = Some(p.bg);
    v.faint_bg_color = p.hover;
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5, p.accent);
    for (w, fill, border, ink) in [
        (&mut v.widgets.noninteractive, p.surface, p.border, p.text),
        (&mut v.widgets.inactive, p.bg, p.border, p.text),
        (&mut v.widgets.hovered, p.hover, p.border_strong, p.text),
        (&mut v.widgets.active, p.selected, p.border_strong, p.text),
        (&mut v.widgets.open, p.hover, p.border_strong, p.text),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, border);
        w.fg_stroke = Stroke::new(1.0, ink);
        w.corner_radius = CornerRadius::same(8);
        w.expansion = 0.0;
    }
    ctx.set_visuals(v);
    ctx.style_mut(|style| {
        style.text_styles.insert(TextStyle::Body, regular(14.0));
        style.text_styles.insert(TextStyle::Button, medium(13.0));
        style.text_styles.insert(TextStyle::Small, regular(12.0));
        style.text_styles.insert(TextStyle::Monospace, mono(13.0));
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.scroll = egui::style::ScrollStyle::floating();
    });
}
