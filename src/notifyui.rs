//! Settings → Notifications: style (Windows notification or the app's own popup), where the
//! popup appears and how it looks, and the reminder sound.

use crate::app::{App, Msg};
use crate::config::{NotifySound, NotifyStyle, PopupAnim, PopupPos, PopupScreen, PopupSize, PopupTheme};
use crate::theme::bold;
use egui::{Color32, ComboBox, CornerRadius, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

fn combo<T: PartialEq + Copy>(ui: &mut Ui, id: &str, v: &mut T, opts: &[(T, &str)]) -> bool {
    let before = *v;
    let cur = opts.iter().find(|o| o.0 == *v).map_or("", |o| o.1);
    ComboBox::from_id_salt(id).width(190.0).selected_text(cur).show_ui(ui, |ui| {
        for (val, label) in opts {
            ui.selectable_value(v, *val, *label);
        }
    });
    *v != before
}

const SCREENS: [(PopupScreen, &str); 2] = [(PopupScreen::Main, "Main screen"), (PopupScreen::Mouse, "Screen with the mouse")];
const CORNERS: [(bool, &str); 2] = [(true, "Rounded"), (false, "Square")];
const TIMEOUTS: [(u32, &str); 6] = [
    (0, "When I close it"),
    (8, "After 8 seconds"),
    (15, "After 15 seconds"),
    (30, "After 30 seconds"),
    (60, "After 1 minute"),
    (300, "After 5 minutes"),
];

impl App {
    /// The notification look-and-sound settings. Returns true when something changed.
    pub fn notification_look_ui(&mut self, ui: &mut Ui) -> bool {
        let pal = self.pal;
        let mut changed = false;
        let hint = |ui: &mut Ui, t: &str| {
            ui.label(RichText::new(t).size(12.0).color(pal.dim));
        };
        let heading = |ui: &mut Ui, t: &str| {
            ui.add_space(8.0);
            ui.label(RichText::new(t).font(bold(13.5)));
        };

        heading(ui, "Every event");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let st = &mut self.settings;
            changed |= crate::theme::check(ui, &mut st.notify_every_start, "Notify me when it starts").changed();
            changed |= crate::theme::check(ui, &mut st.notify_every_end, "Notify me when it ends").changed();
        });
        hint(ui, "On this PC, besides the notifications an event has itself. To choose them for one event, open it and look next to the bell.");

        heading(ui, "Style");
        ui.horizontal(|ui| {
            for (v, label) in [(NotifyStyle::Windows, "Windows notification"), (NotifyStyle::Popup, "Calendar popup")] {
                changed |= crate::theme::radio_value(ui, &mut self.settings.notify_style, v, label).changed();
            }
        });
        let popup = self.settings.notify_style == NotifyStyle::Popup;
        if popup {
            hint(ui, "The app's own popup: you choose where it appears and how it looks. It never takes the keyboard focus, and pauses its timer while the mouse is over it.");
            ui.add_space(4.0);
            ui.horizontal_top(|ui| {
                self.popup_preview(ui);
                ui.add_space(10.0);
                let st = &mut self.settings;
                egui::Grid::new("popup_grid").num_columns(2).spacing(vec2(10.0, 6.0)).show(ui, |ui| {
                    ui.label("Position");
                    changed |= combo(ui, "pp_pos", &mut st.popup_pos, &PopupPos::ALL);
                    ui.end_row();
                    ui.label("Screen");
                    changed |= combo(ui, "pp_screen", &mut st.popup_screen, &SCREENS);
                    ui.end_row();
                    ui.label("Color");
                    ui.horizontal(|ui| {
                        changed |= combo(ui, "pp_theme", &mut st.popup_theme, &PopupTheme::ALL);
                        if st.popup_theme == PopupTheme::Custom {
                            changed |= ui.color_edit_button_srgb(&mut st.popup_color).changed();
                        }
                    });
                    ui.end_row();
                    ui.label("Size");
                    changed |= combo(ui, "pp_size", &mut st.popup_size, &PopupSize::ALL);
                    ui.end_row();
                    ui.label("Corners");
                    changed |= combo(ui, "pp_corners", &mut st.popup_rounded, &CORNERS);
                    ui.end_row();
                    ui.label("Animation");
                    changed |= combo(ui, "pp_anim", &mut st.popup_anim, &PopupAnim::ALL);
                    ui.end_row();
                    ui.label("Goes away");
                    changed |= combo(ui, "pp_timeout", &mut st.popup_timeout, &TIMEOUTS);
                    ui.end_row();
                });
            });
            changed |= crate::theme::check(ui, &mut self.settings.popup_wait_fullscreen, "Wait while a full-screen app, game or presentation is running").changed();
        } else {
            hint(ui, "Windows decides where these appear and how they look. They follow Do Not Disturb and stay in the notification center. Pick \"Calendar popup\" to choose the position, colors and size.");
        }

        heading(ui, "Sound");
        changed |= crate::theme::check(ui, &mut self.settings.notify_sound, "Play a sound").changed();
        ui.add_enabled_ui(self.settings.notify_sound, |ui| {
            let mut pick = false;
            let mut preview = false;
            ui.horizontal(|ui| {
                let st = &mut self.settings;
                let before = st.notify_sound_kind;
                if combo(ui, "snd_kind", &mut st.notify_sound_kind, &NotifySound::ALL) {
                    changed = true;
                    if st.notify_sound_kind == NotifySound::Custom && st.notify_sound_file.trim().is_empty() {
                        st.notify_sound_kind = before;
                        pick = true;
                    } else {
                        preview = true;
                    }
                }
                if ui.button("▶ Listen").clicked() {
                    preview = true;
                }
            });
            if self.settings.notify_sound_kind == NotifySound::Custom {
                ui.horizontal(|ui| {
                    let name = std::path::Path::new(&self.settings.notify_sound_file).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                    crate::bidi::label(ui, &name, crate::theme::font(14.0), pal.dim, ui.available_width() - 130.0, 1);
                    if ui.button("Choose a file…").clicked() {
                        pick = true;
                    }
                });
            }
            let windows_sound = !popup && self.settings.notify_sound_kind == NotifySound::Windows;
            ui.horizontal(|ui| {
                ui.label("Volume");
                ui.add_enabled_ui(!windows_sound, |ui| {
                    let r = ui.add(egui::Slider::new(&mut self.settings.notify_volume, 0..=100).suffix("%"));
                    changed |= r.changed();
                    if r.drag_stopped() {
                        preview = true;
                    }
                });
            });
            if windows_sound {
                hint(ui, "Windows plays its own notification sound at its own volume.");
            }
            ui.add_enabled_ui(popup, |ui| {
                changed |= crate::theme::check(ui, &mut self.settings.notify_repeat, "Keep playing until I snooze or dismiss it").changed();
            });
            if !popup {
                hint(ui, "Repeating needs the Calendar popup style.");
            }
            if preview {
                crate::sound::play(&self.settings, false);
            }
            if pick {
                self.pick_sound_file();
            }
        });

        heading(ui, "Snooze");
        ui.horizontal(|ui| {
            ui.label("Default snooze");
            let mut m = self.settings.snooze_minutes;
            let name = crate::config::snooze_name;
            ComboBox::from_id_salt("snooze").selected_text(name(m)).show_ui(ui, |ui| {
                for v in crate::config::SNOOZE_MINUTES {
                    ui.selectable_value(&mut m, v, name(v));
                }
            });
            if m != self.settings.snooze_minutes {
                self.settings.snooze_minutes = m;
                changed = true;
            }
        });
        hint(
            ui,
            if popup {
                "The popup's Snooze button uses this; the arrow next to it offers 1 minute to 2 hours."
            } else {
                "Windows notifications offer 1, 5, 10, 30 and 60 minutes (Windows allows five choices), with this one swapped in if it's different."
            },
        );
        ui.add_space(6.0);
        if ui.button("Show a test notification").clicked() {
            self.save_settings();
            crate::outside::start_self(&["--test-notification"]);
        }
        changed
    }

    fn pick_sound_file(&mut self) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        crate::files::ask("Choose a reminder sound", "Sounds\0*.wav;*.mp3;*.wma;*.m4a\0All files\0*.*\0\0", move |f| {
            if let Some(p) = f {
                let _ = tx.send(Msg::SoundPicked(p.to_string_lossy().into_owned()));
                ctx.request_repaint();
            }
        });
    }

    /// A small screen with the popup drawn where it will appear, in its colors.
    fn popup_preview(&self, ui: &mut Ui) {
        let pal = self.pal;
        let st = &self.settings;
        let (rect, _) = ui.allocate_exact_size(vec2(168.0, 104.0), Sense::hover());
        let p = ui.painter();
        let screen = rect.shrink(2.0);
        p.rect(screen, CornerRadius::same(6), pal.side, Stroke::new(1.0, pal.line), StrokeKind::Inside);
        // taskbar
        let bar = egui::Rect::from_min_max(pos2(screen.left() + 1.0, screen.bottom() - 9.0), screen.right_bottom() - vec2(1.0, 1.0));
        p.rect_filled(bar, CornerRadius { nw: 0, ne: 0, sw: 5, se: 5 }, pal.line);
        let work = egui::Rect::from_min_max(screen.min, pos2(screen.right(), bar.top()));
        let sample = [0x03, 0x9b, 0xe5];
        let dark = match st.popup_theme {
            PopupTheme::Light => false,
            PopupTheme::Dark => true,
            _ => pal.dark,
        };
        let rgb = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        let (bg, fg, stripe) = match st.popup_theme {
            PopupTheme::EventColor => (rgb(sample), Color32::WHITE, None),
            PopupTheme::Custom => {
                let c = st.popup_color;
                let light = (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) / 255.0 > 0.6;
                (rgb(c), if light { Color32::from_gray(30) } else { Color32::WHITE }, None)
            }
            _ if dark => (Color32::from_rgb(0x2b, 0x2c, 0x30), Color32::from_gray(220), Some(rgb(sample))),
            _ => (Color32::WHITE, Color32::from_gray(60), Some(rgb(sample))),
        };
        let size = vec2(58.0, 24.0) * st.popup_size.scale();
        let m = 5.0;
        use PopupPos::*;
        let x = match st.popup_pos {
            BottomRight | TopRight => work.right() - m - size.x,
            BottomLeft | TopLeft => work.left() + m,
            _ => work.center().x - size.x / 2.0,
        };
        let y = match st.popup_pos {
            BottomRight | BottomLeft | BottomCenter => work.bottom() - m - size.y,
            TopRight | TopLeft | TopCenter => work.top() + m,
            Center => work.center().y - size.y / 2.0,
        };
        let r = egui::Rect::from_min_size(pos2(x, y), size);
        let cr = if st.popup_rounded { CornerRadius::same(4) } else { CornerRadius::ZERO };
        p.rect(r, cr, bg, Stroke::new(1.0, pal.line), StrokeKind::Outside);
        let mut inner = r.shrink(4.0);
        if let Some(s) = stripe {
            p.rect_filled(egui::Rect::from_min_size(r.min, vec2(3.0, r.height())), CornerRadius { nw: cr.nw, sw: cr.sw, ne: 0, se: 0 }, s);
            inner.min.x += 2.0;
        }
        for (i, w) in [0.75f32, 0.5].iter().enumerate() {
            let y = inner.top() + 3.0 + i as f32 * 7.0 * st.popup_size.scale();
            p.line_segment([pos2(inner.left(), y), pos2(inner.left() + inner.width() * w, y)], Stroke::new(if i == 0 { 2.5 } else { 1.5 }, fg));
        }
        // a hint at the second screen when the popup follows the mouse (where the popup isn't)
        if st.popup_screen == PopupScreen::Mouse {
            let (at, align) = if matches!(st.popup_pos, TopRight | TopLeft | TopCenter) { (work.left_bottom() + vec2(6.0, -4.0), egui::Align2::LEFT_BOTTOM) } else { (work.left_top() + vec2(6.0, 4.0), egui::Align2::LEFT_TOP) };
            p.text(at, align, "the mouse's screen", egui::FontId::proportional(10.0), pal.dim);
        }
    }
}
