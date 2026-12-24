//! Calendar views: day/week/4-day time grid, month grid, year, schedule, search results,
//! the mini month, and the right-click menu for events.

use crate::app::{Action, App, CreateDrag, DayDrag, DragMode, DragState};
use crate::bidi;
use crate::model::*;
use crate::quick::DRAFT_ID;
use crate::theme::{self, Pal, bold, font, icon};
use chrono::{Datelike, Duration, Local, NaiveDate};
use egui::{self, Align2, Color32, CursorIcon, FontId, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

const GUTTER: f32 = 64.0;
/// How far left of the usual hours the secondary time zone's hours are.
const SECOND_COL: f32 = 52.0;

/// First day shown in the month grid and the number of week rows.
pub fn month_grid(c: NaiveDate, monday: bool) -> (NaiveDate, usize) {
    let first = month_start(ym_of(c));
    let gs = week_start(first, monday);
    let last = month_start(next_ym(ym_of(c))) - Duration::days(1);
    let weeks = ((last - gs).num_days() / 7 + 1) as usize;
    (gs, weeks)
}

fn round15(m: i64) -> i64 {
    (m + 7).div_euclid(15) * 15
}

pub(crate) fn floor_to(m: i64, step: i64) -> i64 {
    m.div_euclid(step) * step
}

fn weekday_short(d: NaiveDate) -> String {
    d.format("%a").to_string().to_uppercase()
}

/// Draws bidi-correct text inside `inner` (top-aligned). Returns its height.
pub(crate) fn draw_text(p: &Painter, text: &str, f: FontId, color: Color32, inner: Rect, rows: usize) -> f32 {
    let g = bidi::galley(p, text, f, color, inner.width(), rows);
    let h = g.size().y;
    p.galley(pos2(bidi::draw_x(&g, inner.left(), inner.right()), inner.top()), g, color);
    h
}

/// Same, vertically centred in `r`.
pub(crate) fn draw_text_centered(p: &Painter, text: &str, f: FontId, color: Color32, r: Rect) -> f32 {
    let g = bidi::galley(p, text, f, color, r.width(), 1);
    let w = g.size().x;
    let y = r.center().y - g.size().y / 2.0;
    p.galley(pos2(bidi::draw_x(&g, r.left(), r.right()), y), g, color);
    w
}

/// The app logo: a little calendar page with today's date.
pub fn logo(ui: &mut egui::Ui, size: f32, day: u32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    // drawn at the exact pixel size, once
    let ppp = ui.ctx().pixels_per_point();
    let n = (size * ppp).round().max(16.0) as usize;
    let key = Id::unique(("logo", n));
    let tex = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(key)).unwrap_or_else(|| {
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &crate::icon::page(n));
        let t = ui.ctx().load_texture("logo", img, egui::TextureOptions::NEAREST);
        ui.ctx().data_mut(|d| d.insert_temp(key, t.clone()));
        t
    });
    let at = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
    let r = Rect::from_min_size(at, egui::Vec2::splat(n as f32 / ppp));
    let p = ui.painter();
    p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    p.text(
        pos2(r.center().x, r.top() + r.height() * 0.6),
        Align2::CENTER_CENTER,
        day.to_string(),
        bold(size * 0.44),
        Color32::from_rgb(0x0f, 0x62, 0xc2),
    );
}

/// Small month calendar. `month` is the first of the displayed month and is updated by the
/// arrows (if shown). Returns the clicked date.
#[allow(clippy::too_many_arguments)]
pub fn mini_month(
    ui: &mut egui::Ui,
    salt: &str,
    month: &mut NaiveDate,
    selected: NaiveDate,
    today: NaiveDate,
    monday: bool,
    pal: Pal,
    range: Option<(NaiveDate, NaiveDate)>,
    arrows: bool,
    busy: Option<&std::collections::HashMap<NaiveDate, usize>>,
) -> Option<NaiveDate> {
    let mut clicked = None;
    let cell = 30.0f32.min(ui.available_width() / 7.0);
    ui.horizontal(|ui| {
        ui.set_width(cell * 7.0);
        ui.add_space(6.0);
        let label = if arrows { month.format("%B %Y").to_string() } else { month.format("%B").to_string() };
        ui.label(egui::RichText::new(label).font(bold(14.0)).color(pal.text));
        if arrows {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let b = |ui: &mut egui::Ui, ic: &str| {
                    ui.add(
                        egui::Button::new(egui::RichText::new(ic).size(11.0))
                            .frame(false)
                            .corner_radius(14)
                            .min_size(vec2(28.0, 28.0)),
                    )
                    .clicked()
                };
                if b(ui, icon::RIGHT) {
                    *month = month_start(next_ym(ym_of(*month)));
                }
                if b(ui, icon::LEFT) {
                    *month = month_start(prev_ym(ym_of(*month)));
                }
            });
        }
    });
    let (rect, _) = ui.allocate_exact_size(vec2(cell * 7.0, cell * 7.0), Sense::hover());
    let p = ui.painter().clone();
    let gs = week_start(*month, monday);
    for i in 0..7 {
        let d = gs + Duration::days(i);
        let c = pos2(rect.left() + cell * (i as f32 + 0.5), rect.top() + cell * 0.5);
        let s: String = d.format("%a").to_string().chars().take(1).collect();
        p.text(c, Align2::CENTER_CENTER, s, font(11.0), pal.dim);
    }
    for k in 0..42 {
        let d = gs + Duration::days(k);
        let (col, row) = ((k % 7) as f32, (k / 7) as f32 + 1.0);
        let r = Rect::from_min_size(pos2(rect.left() + col * cell, rect.top() + row * cell), vec2(cell, cell));
        let in_month = d.month() == month.month();
        if !arrows && !in_month {
            continue;
        }
        let resp = ui.interact(r, Id::unique(("mini", salt, d)), Sense::click());
        if let Some((a, b)) = range {
            if d >= a && d <= b && a != b {
                let mut rr = r.shrink2(vec2(0.0, 2.0));
                let first = d == a || (k % 7 == 0);
                let last = d == b || (k % 7 == 6);
                if first {
                    rr.min.x += 2.0;
                }
                if last {
                    rr.max.x -= 2.0;
                }
                let rad = egui::CornerRadius {
                    nw: if first { 13 } else { 0 },
                    sw: if first { 13 } else { 0 },
                    ne: if last { 13 } else { 0 },
                    se: if last { 13 } else { 0 },
                };
                p.rect_filled(rr, rad, pal.accent_soft);
            }
        }
        let center = r.center();
        let rad = cell * 0.45;
        let mut txt = if in_month { pal.text } else { pal.dim };
        if d == today {
            p.circle_filled(center, rad, pal.accent);
            txt = pal.on_accent;
        } else if d == selected && range.is_none_or(|(a, b)| a == b) && arrows {
            p.circle_filled(center, rad, pal.accent_soft);
        } else if resp.hovered() {
            p.circle_filled(center, rad, pal.hover);
        } else if let Some(n) = busy.and_then(|b| b.get(&d)).filter(|_| !arrows) {
            // the more events, the stronger the color
            let t = match n {
                0..=2 => 0.13,
                3..=5 => 0.26,
                _ => 0.42,
            };
            p.circle_filled(center, rad, theme::mix(pal.bg, pal.accent, t));
        }
        let resp = match busy.map(|b| b.get(&d).copied().unwrap_or(0)) {
            Some(1) => resp.on_hover_text("1 event"),
            Some(n) if n > 1 => resp.on_hover_text(format!("{n} events")),
            _ => resp,
        };
        let f = if d == today { bold(11.5) } else { font(11.5) };
        p.text(center, Align2::CENTER_CENTER, d.day().to_string(), f, txt);
        if arrows && busy.is_some_and(|b| b.contains_key(&d)) {
            // the small calendar marks busy days with a dot, so its week highlight stays readable
            let c = if d == today { pal.on_accent } else if in_month { pal.accent } else { theme::mix(pal.bg, pal.accent, 0.5) };
            p.circle_filled(pos2(center.x, center.y + rad * 0.68), 1.6, c);
        }
        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            clicked = Some(d);
        }
    }
    clicked
}

/// A calendar visibility row in the sidebar.
pub fn calendar_row(ui: &mut egui::Ui, c: &Calendar, visible: bool, pal: Pal) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r, 8, pal.hover);
    }
    let color = rgb(c.color);
    let bx = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(17.0, 17.0));
    if visible {
        p.rect_filled(bx, 3, color);
        p.text(bx.center(), Align2::CENTER_CENTER, icon::CHECK, font(11.0), theme::on_color(color));
    } else {
        p.rect_stroke(bx, 3, Stroke::new(2.0, color), StrokeKind::Inside);
    }
    let text_r = Rect::from_min_max(pos2(r.left() + 38.0, r.top()), pos2(r.right() - 6.0, r.bottom()));
    draw_text_centered(p, &c.name, font(14.0), pal.text, text_r);
    resp.on_hover_text(format!("{}
Right-click for options", c.name))
}

/// Google-style color picker: named labels as chips, the 11 event colors, and "Default".
/// Returns `Some(choice)` when something is clicked (`Some(None)` = calendar color).
/// Sets `*edit` when the pencil (edit labels) is clicked.
pub fn label_picker(
    ui: &mut egui::Ui,
    current: Option<&str>,
    labels: &[crate::config::Label],
    cal_color: Color32,
    pal: Pal,
    edit: &mut bool,
) -> Option<Option<String>> {
    let mut out = None;
    ui.horizontal_wrapped(|ui| {
        ui.set_max_width(250.0);
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for l in labels {
            let c = event_color(&l.color).unwrap_or(cal_color);
            let sel = current == Some(l.color.as_str());
            let g = ui.painter().layout_no_wrap(l.name.clone(), font(13.0), pal.text);
            let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 40.0, 28.0), Sense::click());
            let p = ui.painter();
            if sel {
                p.rect_filled(r, 14, c);
                p.text(pos2(r.left() + 16.0, r.center().y), Align2::CENTER_CENTER, icon::CHECK, font(11.0), theme::on_color(c));
            } else {
                p.rect_stroke(r, 14, Stroke::new(1.0, if resp.hovered() { pal.dim } else { pal.line }), StrokeKind::Inside);
                p.circle_filled(pos2(r.left() + 16.0, r.center().y), 7.0, c);
            }
            let tc = if sel { theme::on_color(c) } else { pal.text };
            draw_text_centered(p, &l.name, font(13.0), tc, Rect::from_min_max(pos2(r.left() + 30.0, r.top()), pos2(r.right() - 6.0, r.bottom())));
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                out = Some(if sel { None } else { Some(l.color.clone()) });
            }
        }
        if ui.add(egui::Button::new(egui::RichText::new(icon::EDIT).size(12.0)).corner_radius(14).min_size(vec2(28.0, 28.0))).on_hover_text("Edit labels").clicked() {
            *edit = true;
        }
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.set_max_width(250.0);
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for (id, name, c) in EVENT_COLORS {
            let c = rgb(c);
            let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
            ui.painter().circle_filled(r.center(), 9.0, c);
            if current == Some(id) {
                ui.painter().text(r.center(), Align2::CENTER_CENTER, icon::CHECK, font(10.0), theme::on_color(c));
            } else if resp.hovered() {
                ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.5, pal.text));
            }
            let tip = labels.iter().find(|l| l.color == id).map(|l| format!("{} ({name})", l.name)).unwrap_or_else(|| name.to_string());
            if resp.on_hover_text(tip).clicked() {
                out = Some(Some(id.to_string()));
            }
        }
    });
    ui.add_space(4.0);
    let b = egui::Button::new(egui::RichText::new(if current.is_none() { format!("{}  Default", icon::CHECK) } else { "Default".into() }))
        .corner_radius(8)
        .min_size(vec2(240.0, 30.0));
    if ui.add(b).on_hover_text("Use the calendar's color").clicked() {
        out = Some(None);
    }
    out
}

pub(crate) struct Seg {
    pub(crate) ev: usize,
    pub(crate) day: usize,
    pub(crate) s: i64,
    pub(crate) e: i64,
    pub(crate) col: usize,
    pub(crate) ncols: usize,
}

/// Greedy column layout for overlapping events within one day.
pub(crate) fn layout_columns(segs: &mut [Seg], min_len: i64) {
    segs.sort_by(|a, b| a.s.cmp(&b.s).then(b.e.cmp(&a.e)));
    let mut i = 0;
    while i < segs.len() {
        let mut j = i;
        let mut cluster_end = i64::MIN;
        let mut cols: Vec<i64> = vec![];
        while j < segs.len() && (j == i || segs[j].s < cluster_end) {
            let end = segs[j].e.max(segs[j].s + min_len);
            let col = cols.iter().position(|&ce| ce <= segs[j].s).unwrap_or_else(|| {
                cols.push(i64::MIN);
                cols.len() - 1
            });
            cols[col] = end;
            segs[j].col = col;
            cluster_end = cluster_end.max(end);
            j += 1;
        }
        for s in &mut segs[i..j] {
            s.ncols = cols.len();
        }
        i = j;
    }
}

/// The part of an event on `day`, in minutes from its midnight.
fn day_piece(ev: &Event, day: NaiveDate) -> Option<(f32, f32)> {
    let (ds, de) = (local_midnight(day), local_midnight(day + Duration::days(1)));
    (ev.start < de && ev.end > ds).then(|| ((ev.start.max(ds) - ds).num_minutes() as f32, (ev.end.min(de) - ds).num_minutes() as f32))
}

/// Which edges of an event's block can be dragged to stretch it.
struct Edges {
    top: bool,
    bottom: bool,
}

impl Edges {
    fn of(ev: &Event, day: NaiveDate, r: Rect, stretch: bool) -> Edges {
        Edges {
            // a very short block keeps its upper part for moving it
            top: stretch && r.height() >= 28.0 && ev.start >= local_midnight(day),
            bottom: stretch && ev.end <= local_midnight(day + Duration::days(1)),
        }
    }

    fn at(&self, y: f32, r: Rect) -> DragMode {
        let zone = (r.height() * 0.3).min(8.0);
        if self.bottom && y > r.bottom() - zone {
            DragMode::Resize
        } else if self.top && y < r.top() + zone {
            DragMode::ResizeTop
        } else {
            DragMode::Move
        }
    }

    /// Small bars that show where to grab.
    fn grips(&self, p: &Painter, r: Rect, fill: Color32) {
        let c = theme::on_color(fill).gamma_multiply(0.75);
        for (on, y) in [(self.top, r.top() + 3.0), (self.bottom, r.bottom() - 3.0)] {
            if on {
                p.rect_filled(Rect::from_center_size(pos2(r.center().x, y), vec2(22.0, 2.0)), 1, c);
            }
        }
    }
}

impl App {
    /// Right-click menu for an event.
    pub fn event_menu(&mut self, ui: &mut egui::Ui, ev: &Event) {
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return self.task_menu(ui, ev);
        }
        let pal = self.pal;
        ui.set_min_width(250.0);
        let writable = self.writable(ev);
        if writable && ui.button(format!("{}   Edit", icon::EDIT)).clicked() {
            self.actions.push(Action::Edit(ev.key()));
            ui.close();
        }
        if ui.button(format!("{}   Duplicate", icon::COPY)).clicked() {
            self.actions.push(Action::Duplicate(ev.key()));
            ui.close();
        }
        if ui.button(format!("{}   Convert to task", icon::TASK)).clicked() {
            self.actions.push(Action::ToTask(ev.key()));
            ui.close();
        }
        if writable && ui.button(format!("{}   Delete", icon::DELETE)).clicked() {
            self.actions.push(Action::Delete(ev.key()));
            ui.close();
        }
        if let Some(link) = &ev.link {
            if ui.button(format!("{}   Open in Google Calendar", icon::OPEN)).clicked() {
                let _ = crate::model::open_web(link);
                ui.close();
            }
        }
        if writable {
            ui.separator();
            let cal_color = self.cal(&ev.cal_id).map(|c| rgb(c.color)).unwrap_or(pal.accent);
            let mut edit = false;
            if let Some(c) = label_picker(ui, ev.color_id.as_deref(), &self.settings.labels.clone(), cal_color, pal, &mut edit) {
                self.actions.push(Action::Recolor(ev.key(), c));
                ui.close();
            }
            if edit {
                self.modal = Some(crate::app::Modal::Labels);
                ui.close();
            }
        }
    }

    fn draw_event_block(&self, p: &Painter, rect: Rect, ev: &Event, faded: bool, ghost: bool) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let base = self.ev_color(ev);
        let past = ev.end < Local::now();
        let declined = ev.declined();
        let tentative = ev.self_status() == Some("tentative") || ev.self_status() == Some("needsAction");
        let mut fill = if declined || tentative { pal.bg } else { base };
        if past && !ghost && !declined && !tentative {
            fill = theme::mix(fill, pal.bg, 0.35);
        }
        if faded {
            fill = theme::mix(fill, pal.bg, 0.6);
        }
        p.rect_filled(rect, 5, fill);
        p.rect_stroke(rect, 5, Stroke::new(1.0, if declined || tentative { base } else { pal.bg }), StrokeKind::Inside);
        if ghost {
            p.rect_stroke(rect, 5, Stroke::new(1.5, theme::mix(base, Color32::BLACK, 0.25)), StrokeKind::Inside);
        }
        let tc = if declined || tentative { if pal.dark { theme::mix(base, Color32::WHITE, 0.35) } else { base } } else { theme::on_color(fill) };
        // 15 minutes is barely a line high: smaller text, and no padding above and below
        let tiny = rect.height() < 20.0;
        let inner = rect.shrink2(vec2(6.0, if tiny { 0.0 } else { 2.0 }));
        if inner.width() < 4.0 {
            return;
        }
        let clip = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let title = ev.title_or_default();
        let (s, e) = if ghost {
            (self.drag.as_ref().map(|d| d.new_start).unwrap_or(ev.start), self.drag.as_ref().map(|d| d.new_end).unwrap_or(ev.end))
        } else {
            (ev.start, ev.end)
        };
        let time = fmt_time_range(&s, &e, h24);
        if rect.height() < 34.0 {
            let line = if bidi::starts_rtl(&title) { format!("{}, {title}", fmt_time(&s, h24)) } else { format!("{title}, {}", fmt_time(&s, h24)) };
            let g = bidi::galley(&clip, &line, bold(if tiny { 10.5 } else { 12.0 }), tc, inner.width(), 1);
            let y = inner.top() + (inner.height() - g.size().y) / 2.0;
            clip.galley(pos2(bidi::draw_x(&g, inner.left(), inner.right()), y), g, tc);
        } else {
            let rows = (((inner.height() - 16.0) / 16.0).floor() as usize).clamp(1, 4);
            let gh = draw_text(&clip, &title, bold(12.0), tc, inner, rows);
            let mut line = time;
            if ev.recurring() {
                line = format!("{line}  {}", icon::REPEAT);
            }
            let below = Rect::from_min_max(pos2(inner.left(), inner.top() + gh), inner.max);
            let h2 = draw_text(&clip, &line, font(11.5), tc, below, 1);
            if !ev.location.is_empty() && inner.height() > gh + h2 + 14.0 {
                let below2 = Rect::from_min_max(pos2(inner.left(), below.top() + h2), inner.max);
                draw_text(&clip, &ev.location, font(11.5), tc, below2, 1);
            }
        }
    }

    fn draw_chip(&self, p: &Painter, rect: Rect, ev: &Event, rounded_l: bool, rounded_r: bool, text: bool) {
        let pal = self.pal;
        let base = self.ev_color(ev);
        let declined = ev.declined();
        let mut fill = if declined { pal.bg } else { base };
        if ev.end < Local::now() && !declined {
            fill = theme::mix(fill, pal.bg, 0.35);
        }
        let rad = egui::CornerRadius {
            nw: if rounded_l { 4 } else { 0 },
            sw: if rounded_l { 4 } else { 0 },
            ne: if rounded_r { 4 } else { 0 },
            se: if rounded_r { 4 } else { 0 },
        };
        p.rect_filled(rect, rad, fill);
        if declined {
            p.rect_stroke(rect, rad, Stroke::new(1.0, base), StrokeKind::Inside);
        }
        if text {
            let tc = if declined { base } else { theme::on_color(fill) };
            let mut label = ev.title_or_default();
            if !ev.all_day {
                label = format!("{}  {label}", fmt_time(&ev.start, self.settings.use_24h));
            }
            let clip = p.with_clip_rect(rect.intersect(p.clip_rect()));
            draw_text_centered(&clip, &label, bold(12.0), tc, rect.shrink2(vec2(6.0, 0.0)));
        }
    }

    /// Shows an event's full title and time when pointing at it, if its block cuts them off.
    /// `parts`: the texts in the block, their fonts and the width each has.
    fn full_text(&self, resp: egui::Response, p: &Painter, ev: &Event, parts: &[(String, FontId, f32)]) -> egui::Response {
        if !resp.hovered() || self.popup.is_some() || self.quick.is_some() || self.drag.is_some() || self.day_drag.is_some() {
            return resp;
        }
        let cut = parts.iter().any(|(t, f, w)| p.layout_no_wrap(t.clone(), f.clone(), Color32::WHITE).size().x > *w);
        if !cut {
            return resp;
        }
        let pal = self.pal;
        let mut lines = vec![(ev.title_or_default(), bold(13.0), pal.text), (crate::app::describe_when(ev, self.settings.use_24h), font(12.0), pal.dim)];
        if !ev.location.is_empty() {
            lines.push((ev.location.clone(), font(12.0), pal.dim));
        }
        resp.on_hover_ui(|ui| {
            for (t, f, c) in lines {
                let g = bidi::galley(ui.painter(), &t, f, c, 300.0, 4);
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(pos2(bidi::draw_x(&g, r.left(), r.right()), r.top()), g, c);
            }
        })
    }

    /// Ends a day-drag (month view / all-day strip) when the mouse is released.
    fn finish_day_drag(&mut self, ui: &egui::Ui) {
        if self.day_drag.is_some() && ui.input(|i| i.pointer.any_released()) {
            let d = self.day_drag.take().unwrap();
            let days = (d.cur - d.grab).num_days();
            if d.key.1 == DRAFT_ID {
                if let Some(e) = self.draft_event() {
                    self.set_draft_times(e.start + Duration::days(days), e.end + Duration::days(days));
                }
            } else if days != 0 {
                self.actions.push(Action::MoveDays { key: d.key, days });
            }
        }
    }

    // ------------------------------------------------------------------ day / week / 4 days

    /// Width of the hours column, wider when it also shows the secondary time zone.
    fn gutter(&self) -> f32 {
        if self.settings.second_tz.as_deref().and_then(crate::tz::find).is_some() { GUTTER + SECOND_COL } else { GUTTER }
    }

    pub fn time_grid(&mut self, ui: &mut egui::Ui, days: &[NaiveDate]) {
        if days.is_empty() {
            return;
        }
        let pal = self.pal;
        let n = days.len();
        let first = days[0];
        let last = days[n - 1];
        let mut events = self.events_between(first, last);
        events.extend(self.draft_event().filter(|e| e.is_long()));
        let full = ui.available_rect_before_wrap();
        let gutter = self.gutter();
        let col_w = ((full.width() - gutter) / n as f32).max(10.0);
        let col_x = |i: usize| full.left() + gutter + i as f32 * col_w;

        // ---- header with day names and dates (and the alternate calendar's dates under them)
        let alt = self.settings.alt_calendar != crate::config::AltCalendar::Off;
        let (hdr, _) = ui.allocate_exact_size(vec2(full.width(), if alt { 94.0 } else { 78.0 }), Sense::hover());
        let p = ui.painter().clone();
        if self.settings.week_numbers {
            p.text(
                pos2(hdr.left() + gutter / 2.0, hdr.top() + 46.0),
                Align2::CENTER_CENTER,
                format!("W{}", first.iso_week().week()),
                font(11.0),
                pal.dim,
            );
        }
        for (i, d) in days.iter().enumerate() {
            let cx = if n == 1 { col_x(i) + 32.0 } else { col_x(i) + col_w / 2.0 };
            let today = *d == self.today;
            p.text(pos2(cx, hdr.top() + 14.0), Align2::CENTER_CENTER, weekday_short(*d), bold(11.0), if today { pal.accent } else { pal.dim });
            let c = pos2(cx, hdr.top() + 46.0);
            let r = ui.interact(Rect::from_center_size(c, vec2(46.0, 46.0)), Id::unique(("hdr", *d)), Sense::click());
            if today {
                p.circle_filled(c, 23.0, pal.accent);
            } else if r.hovered() {
                p.circle_filled(c, 23.0, pal.hover);
            }
            let tc = if today { pal.on_accent } else if *d < self.today { pal.dim } else { pal.text };
            p.text(c, Align2::CENTER_CENTER, d.day().to_string(), font(25.0), tc);
            if let Some(t) = self.alt_date(*d, false) {
                let g = bidi::galley(&p, &t, font(11.0), pal.dim, col_w.max(40.0), 1);
                p.galley(pos2(bidi::left_x(&g, cx - g.size().x / 2.0), hdr.top() + 74.0), g, pal.dim);
            }
            let r = match self.alt_date(*d, true) {
                Some(t) => r.on_hover_text(format!("{}\n{t}", d.format("%A, %B %-d, %Y"))),
                None => r,
            };
            let r = r.on_hover_cursor(CursorIcon::PointingHand);
            if r.clicked() {
                self.actions.push(Action::GoDay(*d));
            }
            if *d >= self.today {
                r.context_menu(|ui| self.plan_item(ui, *d));
            }
        }

        // ---- all-day strip
        let long: Vec<&Event> = events.iter().filter(|e| e.is_long()).collect();
        let mut rows: Vec<Vec<(usize, usize)>> = vec![];
        let mut placed = vec![];
        for e in &long {
            let Some(i0) = days.iter().position(|d| e.on_day(*d)) else { continue };
            let i1 = days.iter().rposition(|d| e.on_day(*d)).unwrap_or(i0);
            let row = rows
                .iter()
                .position(|r| r.iter().all(|&(a, b)| b < i0 || a > i1))
                .unwrap_or_else(|| {
                    rows.push(vec![]);
                    rows.len() - 1
                });
            rows[row].push((i0, i1));
            placed.push((*e, row, i0, i1));
        }
        let row_h = 24.0;
        let strip_h = rows.len().max(1) as f32 * row_h + 8.0;
        let (strip, strip_resp) = ui.allocate_exact_size(vec2(full.width(), strip_h), Sense::click());
        let tz = Local::now().format("GMT%:z").to_string().replace(":00", "");
        p.text(pos2(strip.left() + gutter - 10.0, strip.top() + 12.0), Align2::RIGHT_CENTER, tz, font(10.0), pal.dim);
        if let Some((z, diff)) = self.second_zone(first) {
            let here = local_at(first, 12 * 60).offset().local_minus_utc() as i64 / 60;
            let resp = ui.interact(Rect::from_min_size(pos2(strip.left(), strip.top() + 2.0), vec2(gutter / 2.0, 20.0)), Id::unique("tz2_label"), Sense::hover());
            p.text(pos2(strip.left() + gutter - SECOND_COL, strip.top() + 12.0), Align2::RIGHT_CENTER, crate::tz::gmt_label(here + diff), font(10.0), pal.dim);
            resp.on_hover_text(&z.display);
        }
        for i in 0..n {
            p.vline(col_x(i), strip.top()..=strip.bottom(), Stroke::new(1.0, pal.line));
        }
        let day_at = |x: f32| days[(((x - col_x(0)) / col_w).floor().max(0.0) as usize).min(n - 1)];
        let dragging_key = self.day_drag.as_ref().map(|d| d.key.clone());
        for (e, row, i0, i1) in &placed {
            let r = Rect::from_min_max(
                pos2(col_x(*i0) + 2.0, strip.top() + 4.0 + *row as f32 * row_h),
                pos2(col_x(*i1 + 1) - 8.0, strip.top() + 2.0 + (*row as f32 + 1.0) * row_h),
            );
            let starts_before = e.start_date() < days[*i0];
            let ends_after = e.last_date() > days[*i1];
            let is_dragged = dragging_key.as_ref() == Some(&e.key());
            if is_dragged {
                p.rect_filled(r, 4, theme::mix(self.ev_color(e), pal.bg, 0.65));
            } else {
                self.draw_chip(&p, r, e, !starts_before, !ends_after, true);
            }
            let draft = e.id == DRAFT_ID;
            if draft {
                self.set_draft_anchor(r);
            }
            let writable = draft || self.writable(e);
            let resp = ui.interact(r, Id::unique(("allday", &e.cal_id, &e.id)), if writable { Sense::click_and_drag() } else { Sense::click() });
            if resp.drag_started() && writable {
                if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                    let d = day_at(o.x);
                    self.day_drag = Some(DayDrag { key: e.key(), grab: d, cur: d });
                    self.popup = None;
                }
            }
            if draft {
                continue;
            }
            resp.context_menu(|ui| self.event_menu(ui, e));
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            let resp = self.full_text(resp, &p, e, &[(e.title_or_default(), bold(12.0), r.width() - 12.0)]);
            if resp.clicked() {
                self.actions.push(Action::Popup(e.key(), r));
            }
            if resp.double_clicked() {
                self.actions.push(Action::Edit(e.key())); // opens the full editor
            }
        }
        // all-day drag ghost
        if let Some(dd) = self.day_drag.clone() {
            if let Some(e) = events.iter().find(|e| e.key() == dd.key && e.is_long()) {
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                    let cur = day_at(pos.x);
                    if let Some(d) = self.day_drag.as_mut() {
                        d.cur = cur;
                    }
                    let shift = (cur - dd.grab).num_days();
                    let (s, l) = (e.start_date() + Duration::days(shift), e.last_date() + Duration::days(shift));
                    if let (Some(a), Some(b)) = (days.iter().position(|d| *d >= s), days.iter().rposition(|d| *d <= l)) {
                        if a <= b {
                            let r = Rect::from_min_max(pos2(col_x(a) + 2.0, strip.top() + 4.0), pos2(col_x(b + 1) - 8.0, strip.top() + 2.0 + row_h));
                            self.draw_chip(&p, r, e, true, true, true);
                        }
                    }
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        }
        self.finish_day_drag(ui);
        if strip_resp.clicked() {
            if let Some(pos) = strip_resp.interact_pointer_pos() {
                let d = day_at(pos.x);
                let anchor = Rect::from_center_size(pos, vec2(8.0, 8.0));
                self.actions.push(Action::New { start: local_midnight(d), end: local_midnight(d + Duration::days(1)), all_day: true, anchor, drag: false });
            }
        }
        p.hline(full.left()..=full.right(), strip.bottom(), Stroke::new(1.0, pal.line));

        // ---- scrollable hour grid
        let old_hh = self.settings.hour_height;
        let grid = ui.available_rect_before_wrap();
        let zoom = ui.input(|i| i.zoom_delta()); // Ctrl + scroll, or a touchpad pinch
        let zoom_at = (zoom != 1.0 && ui.rect_contains_pointer(grid)).then(|| ui.input(|i| i.pointer.hover_pos())).flatten();
        if zoom_at.is_some() {
            self.settings.hour_height = (old_hh * zoom).clamp(32.0, 120.0); // saved on exit
        }
        let hh = self.settings.hour_height;
        let mut sa = egui::ScrollArea::vertical().id_salt(("grid", n)).auto_shrink([false, false]);
        if self.scroll_to_now {
            self.scroll_to_now = false;
            let m = if days.contains(&self.today) { minute_of_day(&Local::now()) as f32 / 60.0 - 2.0 } else { 7.0 };
            let end = (24.0 * hh + 8.0 - grid.height()).max(0.0);
            sa = sa.vertical_scroll_offset((m.max(0.0) * hh).min(end));
        } else if let Some(pos) = zoom_at {
            // keep the time under the mouse where it is
            let y = pos.y - grid.top();
            sa = sa.vertical_scroll_offset(((self.grid_offset + y - 4.0) * hh / old_hh + 4.0 - y).max(0.0));
        }
        let out = sa.show(ui, |ui| self.grid_body(ui, days, &events, col_w));
        self.grid_offset = out.state.clamped_offset().y;
    }

    fn grid_body(&mut self, ui: &mut egui::Ui, days: &[NaiveDate], events: &[Event], col_w: f32) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let n = days.len();
        let hh = self.settings.hour_height;
        let total_h = 24.0 * hh;
        let (rect, bg) = ui.allocate_exact_size(vec2(ui.available_width(), total_h + 8.0), Sense::click_and_drag());
        let top = rect.top() + 4.0;
        let left = rect.left();
        let gutter = self.gutter();
        let col_x = |i: usize| left + gutter + i as f32 * col_w;
        let second = self.second_zone(days[0]).map(|(_, diff)| diff);
        let p = ui.painter().clone();

        let today_col = days.iter().position(|d| *d == self.today);
        let now_y = top + minute_of_day(&Local::now()) as f32 / 60.0 * hh;
        for h in 0..=24 {
            let y = top + h as f32 * hh;
            p.hline(col_x(0) - 8.0..=rect.right(), y, Stroke::new(1.0, pal.line));
            // the current time's label (drawn below) takes the place of an hour it would overlap
            if h > 0 && h < 24 && !(today_col.is_some() && (y - now_y).abs() < 11.0) {
                p.text(pos2(left + gutter - 14.0, y), Align2::RIGHT_CENTER, fmt_minutes(h * 60, h24).to_uppercase(), font(10.5), pal.dim);
                if let Some(diff) = second {
                    let m = (h as i64 * 60 + diff).rem_euclid(1440) as u32;
                    p.text(pos2(left + gutter - SECOND_COL - 4.0, y), Align2::RIGHT_CENTER, fmt_minutes(m, h24).to_uppercase(), font(10.5), pal.dim);
                }
            }
        }
        for i in 0..n {
            p.vline(col_x(i), top..=top + total_h, Stroke::new(1.0, pal.line));
        }

        let pos_to = |pos: Pos2| -> (usize, i64) {
            let i = (((pos.x - col_x(0)) / col_w).floor().max(0.0) as usize).min(n - 1);
            let m = (((pos.y - top) / hh) * 60.0).clamp(0.0, 1440.0) as i64;
            (i, m)
        };
        let dur = self.new_event_len();
        let slot_rect = |i: usize, s: i64, e: i64| {
            Rect::from_min_max(pos2(col_x(i) + 1.0, top + s as f32 / 60.0 * hh + 1.0), pos2(col_x(i) + col_w - 10.0, top + e.min(1440) as f32 / 60.0 * hh - 1.0))
        };

        // ---- where a click would make an event: a faint outline with its time
        let idle = self.drag.is_none() && self.create_drag.is_none() && self.popup.is_none() && self.quick.is_none() && self.menu_slot.is_none();
        if let Some(pos) = bg.hover_pos().filter(|_| idle && col_w > 40.0) {
            let (i, m) = pos_to(pos);
            let s = floor_to(m, 30);
            let r = slot_rect(i, s, s + dur);
            p.rect(r, 5, theme::mix(pal.bg, pal.accent, 0.06), Stroke::new(1.0, theme::mix(pal.bg, pal.accent, 0.35)), StrokeKind::Inside);
            if r.height() >= 16.0 {
                let t = format!("+  {}", fmt_minutes(s as u32, h24));
                p.with_clip_rect(r).text(pos2(r.left() + 6.0, r.top() + 3.0), Align2::LEFT_TOP, t, font(11.0), theme::mix(pal.bg, pal.accent, 0.8));
            }
        }

        // ---- timed events
        let min_len = (15.0f32 * 60.0 / hh).ceil() as i64 + 5;
        let mut segs: Vec<Seg> = vec![];
        for (di, d) in days.iter().enumerate() {
            let ds = local_midnight(*d);
            let de = local_midnight(*d + Duration::days(1));
            let mut day_segs: Vec<Seg> = events
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.is_long())
                .filter(|(_, e)| e.start < de && e.end.max(e.start + Duration::minutes(1)) > ds)
                .map(|(k, e)| {
                    let s = (e.start.max(ds) - ds).num_minutes();
                    let en = (e.end.min(de) - ds).num_minutes();
                    Seg { ev: k, day: di, s, e: en.max(s + 1), col: 0, ncols: 1 }
                })
                .collect();
            layout_columns(&mut day_segs, min_len);
            segs.extend(day_segs);
        }

        let dragging = self.drag.as_ref().map(|d| d.key.clone());
        for sg in &segs {
            let ev = &events[sg.ev];
            let sub_w = (col_w - 12.0) / sg.ncols as f32;
            let x0 = col_x(sg.day) + 1.0 + sg.col as f32 * sub_w;
            let y0 = top + sg.s as f32 / 60.0 * hh;
            let y1 = (top + sg.e as f32 / 60.0 * hh).max(y0 + 18.0);
            let r = Rect::from_min_max(pos2(x0, y0 + 1.0), pos2(x0 + sub_w - 1.0, y1 - 1.0));
            let is_drag = dragging.as_ref() == Some(&ev.key());
            self.draw_event_block(&p, r, ev, is_drag, false);

            let writable = self.writable(ev);
            let resp = ui.interact(r, Id::unique(("seg", &ev.cal_id, &ev.id, sg.day)), if writable { Sense::click_and_drag() } else { Sense::click() });
            let stretch = writable && ev.cal_id != crate::tasks::TASKS_CAL; // tasks have no length
            let modes = Edges::of(ev, days[sg.day], r, stretch);
            if resp.hovered() && dragging.is_none() {
                modes.grips(&p, r, self.ev_color(ev));
            }
            let resp = match resp.hover_pos().map(|h| modes.at(h.y, r)) {
                Some(DragMode::Resize | DragMode::ResizeTop) => resp.on_hover_cursor(CursorIcon::ResizeVertical),
                _ => resp.on_hover_cursor(CursorIcon::PointingHand),
            };
            let w = r.width() - 12.0;
            let title = ev.title_or_default();
            let parts = if r.height() < 34.0 {
                let f = bold(if r.height() < 20.0 { 10.5 } else { 12.0 });
                vec![(format!("{title}, {}", fmt_time(&ev.start, h24)), f, w)]
            } else {
                let rows = ((r.height() - 20.0) / 16.0).floor().clamp(1.0, 4.0);
                // wrapped lines break at words, so they hold a bit less than their full width
                let room = if rows > 1.0 { w * rows * 0.85 } else { w };
                vec![(title, bold(12.0), room), (fmt_time_range(&ev.start, &ev.end, h24), font(11.5), w)]
            };
            let resp = self.full_text(resp, &p, ev, &parts);
            resp.context_menu(|ui| self.event_menu(ui, ev));
            if resp.clicked() {
                self.actions.push(Action::Popup(ev.key(), r));
            }
            if resp.double_clicked() {
                self.actions.push(Action::Edit(ev.key())); // opens the full editor
            }
            if resp.drag_started() && writable && self.drag.is_none() {
                let origin = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
                if let Some(o) = origin {
                    let (pi, pm) = pos_to(o);
                    let grab = local_at(days[pi], pm);
                    let mode = modes.at(o.y, r);
                    self.drag = Some(DragState {
                        key: ev.key(),
                        mode,
                        orig_start: ev.start,
                        orig_end: ev.end,
                        grab_offset_min: (grab - ev.start).num_minutes(),
                        new_start: ev.start,
                        new_end: ev.end,
                    });
                    self.popup = None;
                }
            }
        }

        // ---- the draft of a new event (quick create): move it or stretch either edge
        let draft = self.draft_event().filter(|e| !e.is_long());
        if let Some(ev) = &draft {
            for (di, day) in days.iter().enumerate() {
                let Some((s, e)) = day_piece(ev, *day) else { continue };
                let r = Rect::from_min_max(
                    pos2(col_x(di) + 1.0, top + s / 60.0 * hh + 1.0),
                    pos2(col_x(di) + col_w - 10.0, (top + e / 60.0 * hh).max(top + s / 60.0 * hh + 18.0) - 1.0),
                );
                if dragging.is_some() {
                    continue; // the drag ghost below shows it
                }
                self.draw_event_block(&p, r, ev, false, false);
                if let Some(q) = self.quick.as_mut().filter(|q| q.reveal) {
                    q.reveal = false;
                    ui.scroll_to_rect(r.expand(20.0), None);
                }
                let modes = Edges::of(ev, *day, r, ev.cal_id != crate::tasks::TASKS_CAL);
                modes.grips(&p, r, self.ev_color(ev));
                self.set_draft_anchor(r);
                let resp = ui.interact(r, Id::unique(("draft", di)), Sense::click_and_drag());
                let mode = modes.at(resp.hover_pos().map_or(r.center().y, |h| h.y), r);
                let resp = resp.on_hover_cursor(if matches!(mode, DragMode::Move) { CursorIcon::Grab } else { CursorIcon::ResizeVertical });
                if resp.drag_started() && self.drag.is_none() {
                    if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                        let (pi, pm) = pos_to(o);
                        self.drag = Some(DragState {
                            key: ev.key(),
                            mode: modes.at(o.y, r),
                            orig_start: ev.start,
                            orig_end: ev.end,
                            grab_offset_min: (local_at(days[pi], pm) - ev.start).num_minutes(),
                            new_start: ev.start,
                            new_end: ev.end,
                        });
                    }
                }
            }
        }

        // ---- drag in progress: move / resize
        if let Some(mut d) = self.drag.clone() {
            if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                let (pi, pm) = pos_to(pos);
                match d.mode {
                    DragMode::Move => {
                        let raw = local_at(days[pi], pm) - Duration::minutes(d.grab_offset_min);
                        let ns = local_at(raw.date_naive(), round15(minute_of_day(&raw) as i64));
                        d.new_start = ns;
                        d.new_end = ns + (d.orig_end - d.orig_start);
                    }
                    DragMode::Resize => {
                        let ne = local_at(days[pi], round15(pm));
                        d.new_start = d.orig_start;
                        d.new_end = ne.max(d.orig_start + Duration::minutes(15));
                    }
                    DragMode::ResizeTop => {
                        let ns = local_at(days[pi], round15(pm));
                        d.new_start = ns.min(d.orig_end - Duration::minutes(15));
                        d.new_end = d.orig_end;
                    }
                }
            }
            self.drag = Some(d.clone());
            if let Some(ev) = events.iter().chain(&draft).find(|e| e.key() == d.key) {
                let mut ghost = ev.clone();
                ghost.start = d.new_start;
                ghost.end = d.new_end;
                for (di, day) in days.iter().enumerate() {
                    if let Some((s, e)) = day_piece(&ghost, *day) {
                        let r = Rect::from_min_max(
                            pos2(col_x(di) + 1.0, top + s / 60.0 * hh + 1.0),
                            pos2(col_x(di) + col_w - 10.0, (top + e / 60.0 * hh).max(top + s / 60.0 * hh + 18.0) - 1.0),
                        );
                        self.draw_event_block(&p, r, &ghost, false, true);
                    }
                }
            }
            if ui.input(|i| i.pointer.any_released()) {
                self.drag = None;
                if d.key.1 == DRAFT_ID {
                    self.set_draft_times(d.new_start, d.new_end);
                } else if d.new_start != d.orig_start || d.new_end != d.orig_end {
                    self.actions.push(Action::Reschedule { key: d.key, start: d.new_start, end: d.new_end });
                }
            } else {
                ui.ctx().set_cursor_icon(if matches!(d.mode, DragMode::Move) { CursorIcon::Grabbing } else { CursorIcon::ResizeVertical });
            }
        }

        // ---- create by click or drag on empty space
        if bg.drag_started() && self.drag.is_none() {
            if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                let (i, m) = pos_to(o);
                let a = floor_to(m, 15);
                self.create_drag = Some(CreateDrag { day: days[i], a, b: a + 15 });
            }
        }
        if let Some(cd) = &mut self.create_drag {
            if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                let (_, m) = pos_to(pos);
                cd.b = if m >= cd.a { (round15(m)).max(cd.a + 15) } else { floor_to(m, 15) };
            }
            let (s, e) = (cd.a.min(cd.b), cd.a.max(cd.b).max(cd.a.min(cd.b) + 15));
            let mut anchor = Rect::NOTHING;
            if let Some(di) = days.iter().position(|x| *x == cd.day) {
                let r = Rect::from_min_max(
                    pos2(col_x(di) + 1.0, top + s as f32 / 60.0 * hh + 1.0),
                    pos2(col_x(di) + col_w - 10.0, top + e as f32 / 60.0 * hh - 1.0),
                );
                anchor = r;
                p.rect_filled(r, 5, pal.accent);
                let label = format!("(No title)\n{}", fmt_time_range(&local_at(cd.day, s), &local_at(cd.day, e), h24));
                draw_text(&p.with_clip_rect(r), &label, bold(12.0), pal.on_accent, r.shrink2(vec2(6.0, 2.0)), 2);
            }
            if bg.drag_stopped() || ui.input(|i| i.pointer.any_released()) {
                let day = cd.day;
                self.create_drag = None;
                self.actions.push(Action::New { start: local_at(day, s), end: local_at(day, e), all_day: false, anchor, drag: true });
            }
        }
        if bg.clicked() {
            if let Some(pos) = bg.interact_pointer_pos() {
                let (i, m) = pos_to(pos);
                let s = floor_to(m, 30);
                let anchor = Rect::from_center_size(pos, vec2(8.0, 8.0));
                self.actions.push(Action::New { start: local_at(days[i], s), end: local_at(days[i], s + dur), all_day: false, anchor, drag: false });
            }
        }

        // ---- right-click on empty space: make an event or a task there
        if bg.secondary_clicked() {
            if let Some(pos) = bg.interact_pointer_pos() {
                let (i, m) = pos_to(pos);
                self.menu_slot = Some((days[i], floor_to(m, 30)));
            }
        }
        let mut menu_open = false;
        bg.context_menu(|ui| {
            menu_open = true;
            let Some((day, s)) = self.menu_slot else { return };
            ui.set_min_width(220.0);
            let at = fmt_minutes(s as u32, h24);
            let anchor = days.iter().position(|d| *d == day).map_or(Rect::NOTHING, |i| slot_rect(i, s, s + dur));
            let new = Action::New { start: local_at(day, s), end: local_at(day, s + dur), all_day: false, anchor, drag: true };
            if ui.button(format!("{}   New event at {at}", icon::CALENDAR)).clicked() {
                self.actions.push(new.clone());
                ui.close();
            }
            if ui.button(format!("{}   New task at {at}", icon::TASK)).clicked() {
                self.new_as_task = true;
                self.actions.push(new);
                ui.close();
            }
            if day >= self.today {
                self.plan_item(ui, day);
            }
        });
        if !menu_open {
            self.menu_slot = None;
        } else if let Some((day, s)) = self.menu_slot {
            // keep showing which slot the menu is for
            if let Some(i) = days.iter().position(|d| *d == day) {
                p.rect_stroke(slot_rect(i, s, s + dur), 5, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            }
        }

        // ---- current time line, and the time in the hours column
        if let Some(i) = today_col {
            let y = now_y;
            p.hline(col_x(i)..=col_x(i) + col_w, y, Stroke::new(2.0, pal.now));
            p.circle_filled(pos2(col_x(i), y), 6.0, pal.now);
            let g = p.layout_no_wrap(fmt_time(&Local::now(), h24).to_uppercase(), bold(10.5), Color32::WHITE);
            let pill = Rect::from_min_size(pos2(left + gutter - 12.0 - g.size().x - 10.0, y - 9.0), vec2(g.size().x + 10.0, 18.0));
            p.rect_filled(pill, 9, pal.now);
            p.galley(pos2(pill.left() + 5.0, y - g.size().y / 2.0), g, Color32::WHITE);
        }
    }

    // ------------------------------------------------------------------ month

    /// The mouse wheel over the month view goes to the next / previous month, at most one
    /// step per quarter second, so a touchpad swipe doesn't race through the year.
    fn month_wheel(&mut self, ui: &egui::Ui, area: Rect) {
        if !ui.rect_contains_pointer(area) || self.popup.is_some() || self.quick.is_some() || self.modal.is_some() {
            self.wheel_acc = 0.0;
            return;
        }
        let notches: f32 = ui.input(|i| {
            i.events
                .iter()
                .map(|e| match e {
                    egui::Event::MouseWheel { unit, delta, modifiers, .. } if !modifiers.ctrl && !modifiers.shift => match unit {
                        egui::MouseWheelUnit::Point => delta.y / 50.0,
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Page => delta.y * 3.0,
                    },
                    _ => 0.0,
                })
                .sum()
        });
        if notches == 0.0 {
            return;
        }
        let now = std::time::Instant::now();
        if self.wheel_at.is_some_and(|t| now.duration_since(t).as_millis() < 250) {
            self.wheel_acc = 0.0; // the rest of the same flick
            return;
        }
        self.wheel_acc += notches;
        if self.wheel_acc.abs() >= 0.9 {
            self.step(if self.wheel_acc > 0.0 { -1 } else { 1 });
            self.wheel_acc = 0.0;
            self.wheel_at = Some(now);
        }
    }

    pub fn month_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        // the month, or the custom view's weeks (no month to fade the other days of)
        let (gs, weeks, cur_month) = if self.custom_weeks() {
            let days = self.visible_days();
            (days[0], days.len() / 7, None)
        } else {
            let (gs, weeks) = month_grid(self.cursor, self.settings.week_starts_monday);
            (gs, weeks, Some(self.cursor.month()))
        };
        let mut events = self.events_between(gs, gs + Duration::days(weeks as i64 * 7 - 1));
        events.extend(self.draft_event());
        let full = ui.available_rect_before_wrap();
        self.month_wheel(ui, full);
        let bg = ui.allocate_rect(full, Sense::click());
        let p = ui.painter().clone();
        let hdr_h = 26.0;
        let cell_w = full.width() / 7.0;
        let cell_h = (full.height() - hdr_h) / weeks as f32;
        let slot_h = 22.0;
        let label_h = 30.0;
        let max_slots = (((cell_h - label_h - 4.0) / slot_h).floor() as usize).max(1);
        let date_at = |pos: Pos2| -> NaiveDate {
            let i = (((pos.x - full.left()) / cell_w).floor().max(0.0) as usize).min(6);
            let w = (((pos.y - full.top() - hdr_h) / cell_h).floor().max(0.0) as usize).min(weeks - 1);
            gs + Duration::days((w * 7 + i) as i64)
        };

        for i in 0..7 {
            let d = gs + Duration::days(i);
            p.text(pos2(full.left() + cell_w * (i as f32 + 0.5), full.top() + hdr_h / 2.0 + 2.0), Align2::CENTER_CENTER, weekday_short(d), bold(11.0), pal.dim);
        }
        for w in 0..weeks {
            let y = full.top() + hdr_h + w as f32 * cell_h;
            p.hline(full.left()..=full.right(), y, Stroke::new(1.0, pal.line));
        }
        for i in 1..7 {
            let x = full.left() + i as f32 * cell_w;
            p.vline(x, full.top() + hdr_h..=full.bottom(), Stroke::new(1.0, pal.line));
        }

        // day-drag target highlight
        if let Some(dd) = self.day_drag.clone() {
            if let (Some(pos), Some(e)) = (ui.input(|i| i.pointer.latest_pos()), events.iter().find(|e| e.key() == dd.key)) {
                let cur = date_at(pos);
                if let Some(d) = self.day_drag.as_mut() {
                    d.cur = cur;
                }
                let shift = (cur - dd.grab).num_days();
                let (s, l) = (e.start_date() + Duration::days(shift), e.last_date() + Duration::days(shift));
                let mut d = s;
                while d <= l {
                    let k = (d - gs).num_days();
                    if (0..weeks as i64 * 7).contains(&k) {
                        let r = Rect::from_min_size(
                            pos2(full.left() + (k % 7) as f32 * cell_w, full.top() + hdr_h + (k / 7) as f32 * cell_h),
                            vec2(cell_w, cell_h),
                        );
                        p.rect_filled(r.shrink(1.0), 0, theme::mix(pal.accent_soft, pal.bg, 0.4));
                    }
                    d += Duration::days(1);
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        }
        self.finish_day_drag(ui);

        let mut consumed_click = false;
        for w in 0..weeks {
            let ws = gs + Duration::days(w as i64 * 7);
            let we = ws + Duration::days(6);
            let row_top = full.top() + hdr_h + w as f32 * cell_h;
            let cell = |i: usize| Rect::from_min_size(pos2(full.left() + i as f32 * cell_w, row_top), vec2(cell_w, cell_h));
            if self.settings.week_numbers {
                p.text(pos2(cell(0).left() + 6.0, row_top + 15.0), Align2::LEFT_CENTER, ws.iso_week().week().to_string(), font(10.0), pal.dim);
            }

            let mut occ: Vec<[bool; 7]> = vec![];
            let mut items: Vec<(usize, usize, usize, usize)> = vec![];
            for (k, e) in events.iter().enumerate() {
                if !e.is_long() || e.last_date() < ws || e.start_date() > we {
                    continue;
                }
                let i0 = (e.start_date().max(ws) - ws).num_days() as usize;
                let i1 = (e.last_date().min(we) - ws).num_days() as usize;
                let slot = (0..).find(|s| occ.get(*s).is_none_or(|o: &[bool; 7]| (i0..=i1).all(|i| !o[i]))).unwrap();
                while occ.len() <= slot {
                    occ.push([false; 7]);
                }
                for i in i0..=i1 {
                    occ[slot][i] = true;
                }
                items.push((k, slot, i0, i1));
            }
            for (k, e) in events.iter().enumerate() {
                if e.is_long() {
                    continue;
                }
                let d = e.start_date();
                if d < ws || d > we {
                    continue;
                }
                let i = (d - ws).num_days() as usize;
                let slot = (0..).find(|s| occ.get(*s).is_none_or(|o: &[bool; 7]| !o[i])).unwrap();
                while occ.len() <= slot {
                    occ.push([false; 7]);
                }
                occ[slot][i] = true;
                items.push((k, slot, i, i));
            }
            let mut limit = [max_slots; 7];
            let mut hidden = [0usize; 7];
            for i in 0..7 {
                let deepest = occ.iter().rposition(|o| o[i]).map(|x| x + 1).unwrap_or(0);
                if deepest > max_slots {
                    limit[i] = max_slots - 1;
                    hidden[i] = items.iter().filter(|(_, s, a, b)| *s >= limit[i] && *a <= i && i <= *b).count();
                }
            }

            for i in 0..7 {
                let d = ws + Duration::days(i as i64);
                let r = cell(i);
                let c = pos2(r.center().x, r.top() + 15.0);
                let today = d == self.today;
                let label = if d.day() == 1 { d.format("%b %-d").to_string() } else { d.day().to_string() };
                let lr = Rect::from_center_size(c, vec2(if d.day() == 1 { 56.0 } else { 26.0 }, 26.0));
                let resp = ui.interact(lr, Id::unique(("mday", d)), Sense::click());
                if today {
                    p.rect_filled(lr, 13, pal.accent);
                } else if resp.hovered() {
                    p.rect_filled(lr, 13, pal.hover);
                }
                let tc = if today { pal.on_accent } else if cur_month.is_some_and(|m| d.month() != m) { pal.dim } else { pal.text };
                p.text(c, Align2::CENTER_CENTER, label, if today { bold(12.0) } else { font(12.0) }, tc);
                if let Some(full) = self.alt_date(d, false) {
                    // the alternate date in the corner, or just its day when the cell is narrow
                    let room = r.right() - 6.0 - (lr.right() + 4.0);
                    let mut g = bidi::galley(&p, &full, font(10.5), pal.dim, 300.0, 1);
                    if g.size().x > room {
                        g = bidi::galley(&p, &self.alt_day(d).unwrap_or_default(), font(10.5), pal.dim, 300.0, 1);
                    }
                    if g.size().x <= room {
                        p.galley(pos2(bidi::left_x(&g, r.right() - 6.0 - g.size().x), c.y - g.size().y / 2.0), g, pal.dim);
                    }
                }
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    self.actions.push(Action::GoDay(d));
                    consumed_click = true;
                }
            }

            for (k, slot, i0, i1) in &items {
                let e = &events[*k];
                let y = row_top + label_h + *slot as f32 * slot_h;
                let dragged = self.day_drag.as_ref().is_some_and(|d| d.key == e.key());
                let mut i = *i0;
                while i <= *i1 {
                    if *slot >= limit[i] {
                        i += 1;
                        continue;
                    }
                    let mut j = i;
                    while j < *i1 && *slot < limit[j + 1] {
                        j += 1;
                    }
                    let r = Rect::from_min_max(pos2(cell(i).left() + 4.0, y), pos2(cell(j).right() - 4.0, y + slot_h - 2.0));
                    if e.is_long() {
                        let l = i == *i0 && e.start_date() >= ws;
                        let rr = j == *i1 && e.last_date() <= we;
                        if dragged {
                            p.rect_filled(r, 4, theme::mix(self.ev_color(e), pal.bg, 0.65));
                        } else {
                            self.draw_chip(&p, r, e, l, rr, true);
                        }
                    } else {
                        if ui.rect_contains_pointer(r) {
                            p.rect_filled(r, 4, pal.hover);
                        }
                        let col = self.ev_color(e);
                        let dim = e.end < Local::now() || dragged;
                        p.circle_filled(pos2(r.left() + 8.0, r.center().y), 4.0, if dim { theme::mix(col, pal.bg, 0.4) } else { col });
                        let time = fmt_time(&e.start, h24);
                        let tr = p.text(pos2(r.left() + 18.0, r.center().y), Align2::LEFT_CENTER, &time, font(12.0), pal.dim);
                        let title_r = Rect::from_min_max(pos2(tr.right() + 5.0, r.top()), pos2(r.right() - 2.0, r.bottom()));
                        let tc = if dim { pal.dim } else { pal.text };
                        draw_text_centered(&p.with_clip_rect(r), &e.title_or_default(), bold(12.0), tc, title_r);
                        if e.declined() {
                            p.hline(title_r.left()..=title_r.right(), r.center().y, Stroke::new(1.0, tc));
                        }
                    }
                    let draft = e.id == DRAFT_ID;
                    if draft && i == *i0 {
                        self.set_draft_anchor(r);
                    }
                    let writable = draft || self.writable(e);
                    let resp = ui.interact(r, Id::unique(("mchip", &e.cal_id, &e.id, w, i)), if writable { Sense::click_and_drag() } else { Sense::click() });
                    if resp.drag_started() && writable {
                        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                            let d = date_at(o);
                            self.day_drag = Some(DayDrag { key: e.key(), grab: d, cur: d });
                            self.popup = None;
                        }
                    }
                    if draft {
                        i = j + 1;
                        continue;
                    }
                    resp.context_menu(|ui| self.event_menu(ui, e));
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let before = if e.is_long() { 12.0 } else { 25.0 + p.layout_no_wrap(fmt_time(&e.start, h24), font(12.0), pal.dim).size().x };
                    let resp = self.full_text(resp, &p, e, &[(e.title_or_default(), bold(12.0), r.width() - before)]);
                    if resp.clicked() {
                        self.actions.push(Action::Popup(e.key(), r));
                        consumed_click = true;
                    }
                    if resp.double_clicked() {
                        self.actions.push(Action::Edit(e.key())); // opens the full editor
                    }
                    i = j + 1;
                }
            }
            for i in 0..7 {
                if hidden[i] > 0 {
                    let y = row_top + label_h + limit[i] as f32 * slot_h;
                    let r = Rect::from_min_max(pos2(cell(i).left() + 4.0, y), pos2(cell(i).right() - 4.0, y + slot_h - 2.0));
                    let resp = ui.interact(r, Id::unique(("more", w, i)), Sense::click());
                    if resp.hovered() {
                        p.rect_filled(r, 4, pal.hover);
                    }
                    p.text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, format!("{} more", hidden[i]), bold(12.0), pal.text);
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        self.actions.push(Action::GoDay(ws + Duration::days(i as i64)));
                        consumed_click = true;
                    }
                }
            }
        }

        if bg.clicked() && !consumed_click {
            if let Some(pos) = bg.interact_pointer_pos() {
                if pos.y > full.top() + hdr_h {
                    let d = date_at(pos);
                    let anchor = Rect::from_center_size(pos, vec2(8.0, 8.0));
                    self.actions.push(Action::New { start: local_midnight(d), end: local_midnight(d + Duration::days(1)), all_day: true, anchor, drag: false });
                }
            }
        }
    }

    // ------------------------------------------------------------------ year

    pub fn year_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let year = self.cursor.year();
        let (a, b) = self.visible_range();
        let busy = self.day_counts(a, b);
        let w = ui.available_width();
        let cols = if w > 1000.0 { 4 } else if w > 700.0 { 3 } else { 2 };
        let cell_h = 260.0;
        let mut sa = egui::ScrollArea::vertical().id_salt("year").auto_shrink([false, false]);
        if self.scroll_to_now {
            // start at the current month's row
            self.scroll_to_now = false;
            let end = ((12 / cols) as f32 * cell_h - ui.available_height()).max(0.0);
            sa = sa.vertical_scroll_offset(((self.cursor.month0() as usize / cols) as f32 * cell_h).min(end));
        }
        sa.show(ui, |ui| {
            let w = ui.available_width();
            let cell_w = w / cols as f32;
            let (area, _) = ui.allocate_exact_size(vec2(w, cell_h * (12 / cols + usize::from(12 % cols != 0)) as f32), Sense::hover());
            for m in 0..12u32 {
                let (c, r) = ((m as usize) % cols, (m as usize) / cols);
                let rect = Rect::from_min_size(
                    pos2(area.left() + c as f32 * cell_w + (cell_w - 230.0).max(0.0) / 2.0, area.top() + r as f32 * cell_h + 12.0),
                    vec2(230.0f32.min(cell_w), cell_h - 12.0),
                );
                let mut month = NaiveDate::from_ymd_opt(year, m + 1, 1).unwrap();
                let clicked = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        mini_month(ui, &format!("year{m}"), &mut month, self.cursor, self.today, self.settings.week_starts_monday, pal, None, false, Some(&busy))
                    })
                    .inner;
                if let Some(d) = clicked {
                    self.actions.push(Action::GoDay(d));
                }
                // the month's name opens it in the month view
                let name = NaiveDate::from_ymd_opt(year, m + 1, 1).unwrap();
                let galley = ui.painter().layout_no_wrap(name.format("%B").to_string(), bold(14.0), pal.text);
                let title = Rect::from_min_size(pos2(rect.left() + 2.0, rect.top() - 2.0), vec2(galley.size().x + 10.0, 24.0));
                let resp = ui.interact(title, Id::unique(("year_month", m)), Sense::click());
                if resp.hovered() {
                    let y = title.center().y + galley.size().y / 2.0;
                    ui.painter().hline(title.left() + 6.0..=title.left() + 6.0 + galley.size().x, y, Stroke::new(1.0, pal.text));
                }
                if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Open in month view").clicked() {
                    self.actions.push(Action::GoMonth(name));
                }
            }
        });
    }

    // ------------------------------------------------------------------ schedule & search

    /// One agenda row. Returns true if clicked.
    fn agenda_row(&mut self, ui: &mut egui::Ui, e: &Event, d: NaiveDate, first_of_day: bool, show_year: bool) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
        let p = ui.painter().clone();
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        if resp.hovered() {
            p.rect_filled(Rect::from_min_max(pos2(r.left() + 150.0, r.top()), r.max), 8, pal.hover);
        }
        if first_of_day {
            let today = d == self.today;
            let c = pos2(r.left() + 36.0, r.center().y);
            if today {
                p.circle_filled(c, 17.0, pal.accent);
            }
            p.text(c, Align2::CENTER_CENTER, d.day().to_string(), font(21.0), if today { pal.on_accent } else { pal.text });
            let label = if show_year { d.format("%b %Y, %a") } else { d.format("%b, %a") };
            p.text(pos2(r.left() + 62.0, r.center().y), Align2::LEFT_CENTER, label.to_string().to_uppercase(), bold(11.0), if today { pal.accent } else { pal.dim });
        }
        let x = r.left() + 166.0;
        p.circle_filled(pos2(x, r.center().y), 6.0, self.ev_color(e));
        let when = if e.all_day {
            if e.start_date() == e.last_date() {
                "All day".to_string()
            } else {
                let total = (e.last_date() - e.start_date()).num_days() + 1;
                let idx = (d - e.start_date()).num_days() + 1;
                format!("Day {idx} of {total}")
            }
        } else if e.start_date() == e.last_date() {
            fmt_time_range(&e.start, &e.end, h24)
        } else if d == e.start_date() {
            format!("{} – …", fmt_time(&e.start, h24))
        } else if d == e.last_date() {
            format!("… – {}", fmt_time(&e.end, h24))
        } else {
            "All day".into()
        };
        p.text(pos2(x + 20.0, r.center().y), Align2::LEFT_CENTER, when, font(13.0), pal.text);
        let tx = x + 200.0;
        let avail = (r.right() - tx - 12.0).max(10.0);
        let title_r = Rect::from_min_max(pos2(tx, r.top()), pos2(tx + avail * 0.6, r.bottom()));
        let g = bidi::galley(&p, &e.title_or_default(), bold(13.5), pal.text, title_r.width(), 1);
        let tw = g.size().x;
        p.galley(pos2(tx, r.center().y - g.size().y / 2.0), g, pal.text);
        if e.declined() {
            p.hline(tx..=tx + tw, r.center().y, Stroke::new(1.0, pal.text));
        }
        if !e.location.is_empty() {
            let lr = Rect::from_min_max(pos2(tx + tw + 12.0, r.top()), pos2(r.right() - 12.0, r.bottom()));
            if lr.width() > 30.0 {
                draw_text_centered(&p, &e.location, font(12.5), pal.dim, lr);
            }
        }
        resp.context_menu(|ui| self.event_menu(ui, e));
        if resp.clicked() {
            if show_year {
                self.actions.push(Action::OpenResult(e.clone(), r));
            } else {
                self.actions.push(Action::Popup(e.key(), r));
            }
        }
        if resp.double_clicked() {
            self.actions.push(Action::Edit(e.key())); // opens the full editor
        }
    }

    pub fn schedule_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let from = self.cursor;
        let to = from + Duration::days(59);
        let events = self.events_between(from, to);
        egui::ScrollArea::vertical().id_salt("schedule").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            let mut any = false;
            for k in 0..60 {
                let d = from + Duration::days(k);
                let day_events: Vec<Event> = events.iter().filter(|e| e.on_day(d)).cloned().collect();
                if day_events.is_empty() {
                    continue;
                }
                any = true;
                for (j, e) in day_events.iter().enumerate() {
                    self.agenda_row(ui, e, d, j == 0, false);
                }
                let y = ui.cursor().top() + 2.0;
                ui.painter().hline(ui.max_rect().left()..=ui.max_rect().right(), y, Stroke::new(1.0, pal.line));
                ui.add_space(5.0);
            }
            if !any {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("Nothing planned for the next 60 days").size(16.0).color(pal.dim));
                });
            }
        });
    }

    pub fn search_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let results = self.search.results.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let label = if self.search.running {
                format!("Searching for “{}”…", self.search.last_query)
            } else {
                format!("{} result{} for “{}”", results.len(), if results.len() == 1 { "" } else { "s" }, self.search.last_query)
            };
            ui.label(egui::RichText::new(label).size(17.0).color(pal.text));
            if self.search.running {
                ui.add(egui::Spinner::new().size(16.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::app::icon_button(ui, icon::CLOSE, "Close search (Esc)").clicked() {
                    self.close_search();
                }
            });
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt("search").auto_shrink([false, false]).show(ui, |ui| {
            let mut last: Option<NaiveDate> = None;
            for e in &results {
                let d = e.start_date();
                if last.is_some() && last != Some(d) {
                    let y = ui.cursor().top() + 2.0;
                    ui.painter().hline(ui.max_rect().left()..=ui.max_rect().right(), y, Stroke::new(1.0, pal.line));
                    ui.add_space(5.0);
                }
                self.agenda_row(ui, e, d, last != Some(d), true);
                last = Some(d);
            }
            if results.is_empty() && !self.search.running {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("No matching events").size(16.0).color(pal.dim));
                });
            }
        });
    }
}
