//! Colors, fonts (Windows system fonts) and egui style.

use egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Stroke, TextStyle,
    Theme,
};
use std::path::PathBuf;
use std::sync::Arc;

/// Segoe Fluent Icons / Segoe MDL2 Assets code points (ship with Windows).
pub mod icon {
    pub const MENU: &str = "\u{E700}";
    pub const LEFT: &str = "\u{E76B}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const ADD: &str = "\u{E710}";
    pub const DELETE: &str = "\u{E74D}";
    pub const EDIT: &str = "\u{E70F}";
    pub const CLOSE: &str = "\u{E711}";
    pub const PIN: &str = "\u{E707}";
    pub const CALENDAR: &str = "\u{E787}";
    pub const CLOCK: &str = "\u{E823}";
    pub const VIDEO: &str = "\u{E714}";
    pub const PEOPLE: &str = "\u{E716}";
    pub const TEXT: &str = "\u{E8E4}";
    pub const CHECK: &str = "\u{E73E}";
    pub const OPEN: &str = "\u{E8A7}";
    pub const HELP: &str = "\u{E897}";
    pub const REPEAT: &str = "\u{E8EE}";
    pub const COPY: &str = "\u{E8C8}";
    pub const SEARCH: &str = "\u{E721}";
    pub const MORE: &str = "\u{E712}";
    pub const BELL: &str = "\u{EA8F}";
    pub const LOCK: &str = "\u{E72E}";
    pub const BAG: &str = "\u{E821}";
    pub const TAG: &str = "\u{E8EC}";
    pub const ATTACH: &str = "\u{E723}";
    pub const TASK: &str = "\u{E762}";
    pub const CIRCLE: &str = "\u{EA3A}";
    pub const CHECKED: &str = "\u{E73A}";
    pub const UPLOAD: &str = "\u{E898}";
    pub const UP: &str = "\u{E70E}";
    pub const DOWN: &str = "\u{E70D}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const PINNED: &str = "\u{E840}";
    pub const UNPINNED: &str = "\u{E718}";
    /// (There's none in those: it's from Segoe UI Symbol.)
    pub const CAKE: &str = "\u{1F382}";
}

#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    /// main surface (the calendar card, popups)
    pub bg: Color32,
    /// app chrome behind the card (top bar, sidebar)
    pub side: Color32,
    pub line: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub accent_soft: Color32,
    pub hover: Color32,
    pub now: Color32,
    pub create: Color32,
    pub danger: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            dark,
            bg: hex(0x1e1f20),
            side: hex(0x131314),
            line: hex(0x3c4043),
            text: hex(0xe3e3e3),
            dim: hex(0x9aa0a6),
            accent: hex(0xa8c7fa),
            on_accent: hex(0x062e6f),
            accent_soft: hex(0x004a77),
            hover: hex(0x2d2f31),
            now: hex(0xf28b82),
            create: hex(0x37393b),
            danger: hex(0xf28b82),
        }
    } else {
        Pal {
            dark,
            bg: hex(0xffffff),
            side: hex(0xf8fafd),
            line: hex(0xdde3ea),
            text: hex(0x1f1f1f),
            dim: hex(0x5f6368),
            accent: hex(0x0b57d0),
            on_accent: hex(0xffffff),
            accent_soft: hex(0xc2e7ff),
            hover: hex(0xeceff3),
            now: hex(0xea4335),
            create: hex(0xffffff),
            danger: hex(0xb3261e),
        }
    }
}

/// Readable text color on top of an event color.
pub fn on_color(c: Color32) -> Color32 {
    let l = 0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32;
    if l > 175.0 { hex(0x1f1f1f) } else { Color32::WHITE }
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

fn fonts_dir() -> PathBuf {
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    win.join("Fonts")
}

fn read_first(names: &[&str]) -> Option<Vec<u8>> {
    let dir = fonts_dir();
    names.iter().find_map(|n| std::fs::read(dir.join(n)).ok())
}

/// Uses the fonts Windows already has (Segoe UI + Segoe Fluent Icons) instead of bundling any.
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    let regular = read_first(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]);
    let semibold = read_first(&["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);
    let icons = read_first(&["SegoeIcons.ttf", "segmdl2.ttf"]);
    let symbols = read_first(&["seguisym.ttf"]);

    let mut prop = vec![];
    let mut boldf = vec![];
    if let Some(b) = regular {
        fonts.font_data.insert("ui".into(), Arc::new(FontData::from_owned(b)));
        prop.push("ui".to_string());
    }
    if let Some(b) = semibold {
        fonts.font_data.insert("ui-bold".into(), Arc::new(FontData::from_owned(b)));
        boldf.push("ui-bold".to_string());
    } else {
        boldf.extend(prop.clone());
    }
    for (name, data, down) in [("icons", icons, ICON_DOWN), ("symbols", symbols, 0.0)] {
        if let Some(b) = data {
            let tweak = FontTweak { y_offset_factor: down, ..Default::default() };
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(b).tweak(tweak)));
            prop.push(name.into());
            boldf.push(name.into());
        }
    }
    fonts.families.insert(FontFamily::Proportional, prop.clone());
    fonts.families.insert(FontFamily::Monospace, prop);
    fonts.families.insert(FontFamily::Name("bold".into()), boldf);
    ctx.set_fonts(fonts);
}

pub fn setup_style(ctx: &egui::Context) {
    for theme in [Theme::Light, Theme::Dark] {
        let p = pal(theme == Theme::Dark);
        ctx.style_mut_of(theme, |s| {
            s.text_styles = [
                (TextStyle::Small, font(11.0)),
                (TextStyle::Body, font(14.0)),
                (TextStyle::Button, font(14.0)),
                (TextStyle::Heading, font(22.0)),
                (TextStyle::Monospace, font(13.0)),
            ]
            .into();
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.spacing.interact_size.y = 30.0;
            s.spacing.scroll = egui::style::ScrollStyle::floating();
            s.spacing.combo_height = 320.0;
            let v = &mut s.visuals;
            v.panel_fill = p.side;
            v.window_fill = p.bg;
            v.extreme_bg_color = if p.dark { hex(0x28292a) } else { hex(0xf0f4f9) };
            v.faint_bg_color = p.hover;
            v.hyperlink_color = p.accent;
            v.selection.bg_fill = p.accent_soft;
            v.selection.stroke = Stroke::new(1.0, p.accent);
            v.window_corner_radius = CornerRadius::same(14);
            v.menu_corner_radius = CornerRadius::same(10);
            v.window_stroke = Stroke::new(1.0, p.line);
            v.override_text_color = None;
            for w in [
                &mut v.widgets.noninteractive,
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
                &mut v.widgets.open,
            ] {
                w.corner_radius = CornerRadius::same(8);
            }
            v.widgets.noninteractive.fg_stroke.color = p.text;
            v.widgets.noninteractive.bg_stroke.color = p.line;
            v.widgets.inactive.fg_stroke.color = p.text;
            v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            v.widgets.inactive.bg_fill = p.hover;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.line);
            v.widgets.hovered.weak_bg_fill = p.hover;
            v.widgets.hovered.bg_fill = p.hover;
            v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.line);
            v.widgets.hovered.fg_stroke.color = p.text;
            v.widgets.active.weak_bg_fill = p.accent_soft;
            v.widgets.active.bg_fill = p.accent_soft;
            v.widgets.active.fg_stroke.color = p.text;
            v.widgets.open.weak_bg_fill = p.hover;
            v.widgets.open.fg_stroke.color = p.text;
        });
    }
}

/// How much lower than their font has them icons are drawn (part of their size), so they're level
/// with the text beside them.
pub const ICON_DOWN: f32 = 0.15;

/// An icon exactly in the middle of a shape.
pub fn icon_in(p: &egui::Painter, center: egui::Pos2, ic: &str, size: f32, color: Color32) {
    if ic == icon::CAKE {
        // (that font has it at another height)
        let g = p.layout_no_wrap(ic.into(), font(size), color);
        p.galley(center - g.mesh_bounds.center().to_vec2(), g, color);
        return;
    }
    p.text(center - egui::vec2(0.0, size * ICON_DOWN), egui::Align2::CENTER_CENTER, ic, font(size), color);
}

/// A Windows 11 style checkbox: a clear outline when off, filled with the accent color when on.
pub fn check(ui: &mut egui::Ui, on: &mut bool, text: impl Into<String>) -> egui::Response {
    let mut resp = choice(ui, *on, text.into(), false);
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp
}

/// A Windows 11 style option button (one of several).
pub fn radio(ui: &mut egui::Ui, selected: bool, text: impl Into<String>) -> egui::Response {
    choice(ui, selected, text.into(), true)
}

/// Option button that sets `current` to `value` when clicked.
pub fn radio_value<T: PartialEq>(ui: &mut egui::Ui, current: &mut T, value: T, text: impl Into<String>) -> egui::Response {
    let mut resp = radio(ui, *current == value, text);
    if resp.clicked() && *current != value {
        *current = value;
        resp.mark_changed();
    }
    resp
}

fn choice(ui: &mut egui::Ui, on: bool, text: String, round: bool) -> egui::Response {
    use egui::{Rect, Sense, Shape, StrokeKind, TextStyle, pos2, vec2};
    let (bx, gap) = (18.0, 8.0);
    let v = ui.visuals().clone();
    let font = TextStyle::Button.resolve(ui.style());
    let galley = ui.painter().layout(text, font, v.text_color(), (ui.available_width() - bx - gap).max(40.0));
    let h = galley.size().y.max(ui.spacing().interact_size.y);
    let (r, resp) = ui.allocate_exact_size(vec2(bx + gap + galley.size().x, h), Sense::click());
    if !ui.is_rect_visible(r) {
        return resp;
    }
    let p = ui.painter();
    let accent = v.selection.stroke.color;
    // the mark on the accent color: dark on the light blue of the dark theme, white otherwise
    let mark = if v.dark_mode { hex(0x062e6f) } else { Color32::WHITE };
    // (the middle of the letters is a bit under the middle of their line)
    let b = Rect::from_center_size(pos2(r.left() + bx / 2.0, r.center().y + 1.0), vec2(bx, bx));
    let enabled = ui.is_enabled();
    let fade = |c: Color32| if enabled { c } else { c.gamma_multiply(0.45) };
    let border = if resp.hovered() { v.text_color() } else { v.weak_text_color() };
    let hover_fill = if resp.hovered() { v.widgets.hovered.bg_fill } else { Color32::TRANSPARENT };
    if round {
        if on {
            p.circle_filled(b.center(), bx / 2.0, fade(accent));
            p.circle_filled(b.center(), if resp.hovered() { 5.0 } else { 4.0 }, mark);
        } else {
            p.circle(b.center(), bx / 2.0 - 0.5, hover_fill, Stroke::new(1.0, fade(border)));
        }
    } else if on {
        p.rect_filled(b, 4, fade(accent));
        let s = Stroke::new(1.8, mark);
        let pts = vec![pos2(b.left() + 4.5, b.center().y + 0.5), pos2(b.left() + 7.6, b.bottom() - 4.8), pos2(b.right() - 4.2, b.top() + 5.0)];
        p.add(Shape::line(pts, s));
    } else {
        p.rect(b, 4, hover_fill, Stroke::new(1.0, fade(border)), StrokeKind::Inside);
    }
    p.galley(pos2(b.right() + gap, r.center().y - galley.size().y / 2.0), galley, fade(v.text_color()));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
