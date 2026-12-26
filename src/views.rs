//! Calendar views: day/week/4-day time grid, month grid, year, schedule, search results,
//! the mini month, and the right-click menu for events.

use crate::app::{Action, App, CreateDrag, DayDrag, DragMode, DragState, struck};
use crate::bidi;
use crate::birthdays::BIRTHDAYS_CAL;
use crate::model::*;
use crate::quick::DRAFT_ID;
use crate::tasks::TASKS_CAL;
use crate::taskui::DONE;
use crate::theme::{self, Pal, bold, font, icon};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime};
use egui::{self, Align2, Color32, CursorIcon, FontId, Id, Painter, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, TextFormat, Vec2, pos2, vec2};
use std::collections::{BTreeMap, HashMap};

const GUTTER: f32 = 64.0;
/// How far left of the usual hours the secondary time zone's hours are.
const SECOND_COL: f32 = 52.0;
/// Rows of all-day events that are shown before it says "3 more".
const STRIP_ROWS: usize = 4;
/// Days in the schedule, and how many more "Show later events" adds.
pub const AGENDA_DAYS: i64 = 60;
/// A schedule this wide has less room between its columns.
const NARROW: f32 = 600.0;

/// First day shown in the month grid and the number of week rows. (Without weekends, a week in
/// which only those are in this month isn't there.)
pub fn month_grid(c: NaiveDate, monday: bool, weekends: bool) -> (NaiveDate, usize) {
    let (mut first, mut last) = (month_start(ym_of(c)), month_start(next_ym(ym_of(c))) - Duration::days(1));
    while !weekends && is_weekend(first) {
        first += Duration::days(1);
    }
    while !weekends && is_weekend(last) {
        last -= Duration::days(1);
    }
    let gs = week_start(first, monday);
    (gs, ((last - gs).num_days() / 7 + 1) as usize)
}

fn round15(m: i64) -> i64 {
    (m + 7).div_euclid(15) * 15
}

/// Where something goes that's dragged to minute `m`: to a quarter of an hour. If it's hardly moved
/// up or down it keeps the time it had (`was`, 10:05 say).
fn moved_to(m: i64, was: i64) -> i64 {
    let off = m.rem_euclid(1440) - was;
    if off.abs() < 8 { m - off } else { round15(m) }
}

/// The same for an edge: a quarter of an hour, or where it was if that's closer.
fn closest(m: i64, was: i64) -> i64 {
    let q = round15(m);
    if (m - was).abs() <= (m - q).abs() { was } else { q }
}

pub(crate) fn floor_to(m: i64, step: i64) -> i64 {
    m.div_euclid(step) * step
}

/// The times between where the mouse was pressed and where it is now, up or down: from one quarter
/// of an hour to another.
fn dragged_out(pressed: i64, now: i64) -> (i64, i64) {
    let (a, b) = (round15(pressed), round15(now));
    let one = floor_to(now, 15).min(1425);
    if a == b { (one, one + 15) } else { (a.min(b), a.max(b)) }
}

fn weekday_short(d: NaiveDate) -> String {
    d.format("%a").to_string().to_uppercase()
}

/// Draws bidi-correct text inside `inner` (top-aligned). Returns its height.
pub(crate) fn draw_text(p: &Painter, text: &str, f: FontId, color: Color32, inner: Rect, rows: usize) -> f32 {
    draw_fmt(p, text, TextFormat::simple(f, color), inner, rows, false).y
}

/// Same, vertically centred in `r`. Returns its width.
pub(crate) fn draw_text_centered(p: &Painter, text: &str, f: FontId, color: Color32, r: Rect) -> f32 {
    draw_fmt(p, text, TextFormat::simple(f, color), r, 1, true).x
}

/// Same, in any format (with a line through it, say). Returns its size.
fn draw_fmt(p: &Painter, text: &str, fmt: TextFormat, r: Rect, rows: usize, centered: bool) -> Vec2 {
    let color = fmt.color;
    let g = p.layout_job(bidi::job(p, text, fmt, r.width(), rows));
    let size = g.size();
    let y = if centered { r.center().y - size.y / 2.0 } else { r.top() };
    p.galley(pos2(bidi::draw_x(&g, r.left(), r.right()), y), g, color);
    size
}

/// How far below its top a text's first line stands.
pub(crate) fn baseline(g: &egui::Galley) -> f32 {
    g.rows.first().and_then(|r| Some(r.pos.y + r.glyphs.first()?.pos.y)).unwrap_or(g.size().y * 0.8)
}

/// How big the text in an event's block is: a quarter of an hour is barely a line high.
pub(crate) fn block_size(height: f32) -> f32 {
    if height < 13.0 {
        9.5
    } else if height < 20.0 {
        10.5
    } else {
        12.0
    }
}

/// The space on both sides of an event's text.
fn block_pad(width: f32) -> f32 {
    if width < 60.0 { 3.0 } else { 6.0 }
}

/// How an event's title is written: with a line through it if it's done or declined.
fn title_fmt(ev: &Event, f: FontId, color: Color32) -> TextFormat {
    if ev.declined() || ev.event_type == DONE { struck(f, color) } else { TextFormat::simple(f, color) }
}

/// A task's circle, ticked if it's done; or a cake for a birthday.
fn mark_of(ev: &Event) -> Option<&'static str> {
    match ev.event_type.as_str() {
        _ if ev.birthday() => Some(icon::CAKE),
        _ if ev.cal_id != TASKS_CAL => None,
        DONE => Some(icon::CHECKED),
        _ => Some(icon::CIRCLE),
    }
}

/// Draws that where its title begins (`w` wide, in the first `h` of `r`). Gives back its place, and
/// what's left for the text.
fn draw_mark(p: &Painter, ev: &Event, r: Rect, w: f32, h: f32, color: Color32) -> (Option<Rect>, Rect) {
    let Some(mark) = mark_of(ev).filter(|_| r.width() > 2.5 * w) else { return (None, r) };
    let (at, rest) = if bidi::starts_rtl(&ev.title) {
        let x = r.right() - w;
        (Rect::from_min_size(pos2(x, r.top()), vec2(w, h)), r.with_max_x(x))
    } else {
        (Rect::from_min_size(r.min, vec2(w, h)), r.with_min_x(r.left() + w))
    };
    // (a little to the side the title isn't on; level with the title, which is higher in a tile
    // that's barely a line high. The cake is as high as the tile allows.)
    let down = if r.height() < 20.0 || mark == icon::CAKE { 0.0 } else { (w - 3.5) * theme::ICON_DOWN };
    let c = at.center() + vec2(if at.left() > rest.left() { 1.5 } else { -1.5 }, down);
    theme::icon_in(p, c, mark, w - 3.5, color);
    (Some(Rect::from_center_size(c, at.size())), rest)
}

/// Minutes from the midnight that begins `day` to `t`, by the clock on the wall. (On the days it's
/// changed, one hour is missing or comes twice.)
fn clock(t: &DateTime<Local>, day: NaiveDate) -> i64 {
    (t.naive_local() - day.and_time(NaiveTime::MIN)).num_minutes()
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
    // the date, in the middle of the page by what's seen of it (a row of text has more room above
    // the digits than below them)
    let (middle, room) = crate::icon::room(n);
    let date = p.layout_no_wrap(day.to_string(), bold(r.height() * room * 1.1), Color32::from_rgb(0x55, 0x2c, 0xe0));
    p.galley(pos2(r.center().x, r.top() + r.height() * middle) - date.mesh_bounds.center().to_vec2(), date, Color32::PLACEHOLDER);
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

/// A calendar visibility row in the sidebar, and the button for its menu.
pub fn calendar_row(ui: &mut egui::Ui, c: &Calendar, visible: bool, pal: Pal) -> (egui::Response, egui::Response) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let dots = r.with_min_x(r.right() - 32.0);
    let more = ui.interact(dots, resp.id.with("more"), Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&more));
    let hot = resp.hovered() || more.hovered() || open;
    let p = ui.painter();
    if hot {
        p.rect_filled(r, 8, pal.hover);
        if more.hovered() || open {
            p.circle_filled(dots.center(), 13.0, theme::mix(pal.hover, pal.text, 0.12));
        }
        p.text(dots.center(), Align2::CENTER_CENTER, icon::MORE, font(12.0), pal.text);
    }
    let color = rgb(c.color);
    let bx = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(17.0, 17.0));
    if visible {
        p.rect_filled(bx, 3, color);
        theme::icon_in(p, bx.center(), icon::CHECK, 11.0, theme::on_color(color));
    } else {
        p.rect_stroke(bx, 3, Stroke::new(2.0, color), StrokeKind::Inside);
    }
    let x = r.left() + 38.0;
    let g = bidi::galley(p, &c.name, font(14.0), pal.text, if hot { dots.left() } else { r.right() - 6.0 } - x, 1);
    p.galley(pos2(bidi::left_x(&g, x), r.center().y - g.size().y / 2.0), g, pal.text);
    let tip = match c.id.as_str() {
        TASKS_CAL => "Google Tasks with a date, and tasks waiting to be added",
        BIRTHDAYS_CAL => "Birthdays in your Google Calendar, and those of your Google contacts",
        _ => &c.name,
    };
    (bidi::tip(resp, tip), more.on_hover_text("Options"))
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
                theme::icon_in(ui.painter(), r.center(), icon::CHECK, 10.0, theme::on_color(c));
            } else if resp.hovered() {
                ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.5, pal.text));
            }
            let tip = labels.iter().find(|l| l.color == id).map(|l| format!("{} ({name})", bidi::isolate(&l.name))).unwrap_or_else(|| name.to_string());
            if bidi::tip(resp, &tip).clicked() {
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

/// A piece of an event in the hours of one day.
pub(crate) struct Seg {
    pub(crate) ev: usize,
    pub(crate) day: usize,
    /// From one minute of the day to another.
    pub(crate) s: i64,
    pub(crate) e: i64,
    /// Which column it's in, of how many, and how many it fills.
    pub(crate) col: usize,
    pub(crate) ncols: usize,
    pub(crate) span: usize,
}

/// Greedy column layout for overlapping events within one day. Each is as wide as there's room to
/// its right.
pub(crate) fn layout_columns(segs: &mut [Seg], min_len: i64) {
    segs.sort_by(|a, b| a.s.cmp(&b.s).then(b.e.cmp(&a.e)));
    let end = |s: &Seg| s.e.max(s.s + min_len);
    let mut i = 0;
    while i < segs.len() {
        let mut j = i;
        let mut cluster_end = i64::MIN;
        let mut cols: Vec<i64> = vec![];
        while j < segs.len() && (j == i || segs[j].s < cluster_end) {
            let col = cols.iter().position(|&ce| ce <= segs[j].s).unwrap_or_else(|| {
                cols.push(i64::MIN);
                cols.len() - 1
            });
            cols[col] = end(&segs[j]);
            segs[j].col = col;
            cluster_end = cluster_end.max(cols[col]);
            j += 1;
        }
        for k in i..j {
            let me = &segs[k];
            let next = segs[i..j].iter().filter(|x| x.col > me.col && x.s < end(me) && end(x) > me.s).map(|x| x.col).min();
            let span = next.unwrap_or(cols.len()) - me.col;
            (segs[k].ncols, segs[k].span) = (cols.len(), span);
        }
        i = j;
    }
}

/// The part of an event on `day`, in minutes from its midnight.
fn day_piece(ev: &Event, day: NaiveDate) -> Option<(i64, i64)> {
    let (s, e) = (clock(&ev.start, day), clock(&ev.end, day));
    (s < 1440 && e.max(s + 1) > 0).then(|| (s.max(0), e.min(1440).max(s.max(0) + 1)))
}

/// Puts events that last whole days into rows: which one, its row, and its first and last column.
fn strip_rows(events: &[Event], days: &[NaiveDate]) -> Vec<(usize, usize, usize, usize)> {
    let mut rows: Vec<Vec<(usize, usize)>> = vec![];
    let mut out = vec![];
    for (k, e) in events.iter().enumerate().filter(|(_, e)| e.is_long()) {
        let Some(a) = days.iter().position(|d| e.on_day(*d)) else { continue };
        let b = days.iter().rposition(|d| e.on_day(*d)).unwrap_or(a);
        let row = rows.iter().position(|r| r.iter().all(|&(x, y)| y < a || x > b)).unwrap_or_else(|| {
            rows.push(vec![]);
            rows.len() - 1
        });
        rows[row].push((a, b));
        out.push((k, row, a, b));
    }
    out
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
        if r.height() < 30.0 {
            return; // (they'd run into the title)
        }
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
        if ev.cal_id == TASKS_CAL {
            return self.task_menu(ui, ev);
        }
        let pal = self.pal;
        ui.set_min_width(250.0);
        let writable = self.writable(ev);
        if writable && ui.button(format!("{}   Edit", icon::EDIT)).clicked() {
            self.actions.push(Action::Edit(ev.key()));
            ui.close();
        }
        if !ev.birthday() && ui.button(format!("{}   Duplicate", icon::COPY)).clicked() {
            self.actions.push(Action::Duplicate(ev.key()));
            ui.close();
        }
        if !ev.birthday() && ui.button(format!("{}   Convert to task", icon::TASK)).clicked() {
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

    /// Draws an event in the hours. Gives back where a task's circle is.
    fn draw_event_block(&self, p: &Painter, rect: Rect, ev: &Event, faded: bool, ghost: bool) -> Option<Rect> {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let base = self.ev_color(ev);
        let past = ev.end < right_now() || ev.event_type == DONE;
        let declined = ev.declined();
        let tentative = ev.self_status() == Some("tentative") || ev.self_status() == Some("needsAction");
        let mut fill = if declined || tentative { pal.bg } else { base };
        if past && !ghost && !declined && !tentative {
            fill = theme::mix(fill, pal.bg, 0.35);
        }
        if faded {
            fill = theme::mix(fill, pal.bg, 0.6);
        }
        // a line in the background's color keeps neighbors apart (a quarter of an hour has no room
        // for it above and below)
        let edge = if declined || tentative { base } else { pal.bg };
        let low = edge == pal.bg && rect.height() < 13.0;
        p.rect_filled(if low { rect.shrink2(vec2(1.0, 0.0)) } else { rect }, 5, fill);
        if !low {
            p.rect_stroke(rect, 5, Stroke::new(1.0, edge), StrokeKind::Inside);
        }
        if ghost {
            p.rect_stroke(rect, 5, Stroke::new(1.5, theme::mix(base, Color32::BLACK, 0.25)), StrokeKind::Inside);
        }
        let tc = if declined || tentative { if pal.dark { theme::mix(base, Color32::WHITE, 0.35) } else { base } } else { theme::on_color(fill) };
        // (15 minutes is barely a line high: no padding above and below)
        let tiny = rect.height() < 20.0;
        let inner = rect.shrink2(vec2(block_pad(rect.width()), if tiny { 0.0 } else { 2.0 }));
        if inner.width() < 4.0 {
            return None;
        }
        let clip = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let title = ev.title_or_default();
        let rtl = bidi::starts_rtl(&title);
        let size = block_size(rect.height());
        let fmt = title_fmt(ev, bold(size), tc);
        // text on the side the title begins at
        let beside = |text: &str, r: Rect| {
            let g = clip.layout_no_wrap(text.to_string(), font(size - 0.5), tc);
            let x = if rtl { r.right() - g.size().x } else { r.left() };
            (g.size(), pos2(x, r.top()), g)
        };
        if rect.height() < 34.0 {
            let (mark, r) = draw_mark(&clip, ev, inner, size + 3.0, inner.height(), tc);
            let head = clip.layout_job(bidi::job(&clip, &title, fmt, r.width(), 1));
            // (letters hang a bit low in their line, which shows when there's no room around them)
            let y = r.center().y - head.size().y / 2.0 - if tiny { 1.0 } else { 0.0 };
            let (w, line) = (head.size().x, y + baseline(&head));
            clip.galley(pos2(bidi::draw_x(&head, r.left(), r.right()), y), head, tc);
            // the time comes after the title, if there's room for all of it
            let time = fmt_time(&ev.start, h24);
            let rest = if rtl { r.with_max_x(r.right() - w) } else { r.with_min_x(r.left() + w) };
            let (room, at, g) = beside(&if rtl { format!("{time} ,") } else { format!(", {time}") }, rest);
            if room.x <= rest.width() {
                clip.galley(pos2(at.x, line - baseline(&g)), g, tc);
            }
            return mark;
        }
        let (mark, r) = draw_mark(&clip, ev, inner, size + 3.0, 16.0, tc);
        let rows = (((inner.height() - 16.0) / 16.0).floor() as usize).clamp(1, 4);
        let below = r.with_min_y(r.top() + draw_fmt(&clip, &title, fmt, r, rows, false).y);
        // as much about the time as there's room for
        let (from, repeat) = (fmt_time(&ev.start, h24), format!("  {}", icon::REPEAT));
        let mut times = vec![from.clone()];
        if ev.cal_id != TASKS_CAL {
            times.insert(0, fmt_time_range(&ev.start, &ev.end, h24));
        }
        if ev.recurring() {
            times = times.into_iter().flat_map(|t| [format!("{t}{repeat}"), t]).collect();
        }
        let mut fits = times.iter().map(|t| beside(t, below)).filter(|x| x.0.x <= below.width());
        let (room, at, g) = fits.next().unwrap_or_else(|| {
            let g = clip.layout_no_wrap(from, font(10.0), tc);
            (g.size(), below.min, g)
        });
        if room.x <= below.width() + 1.0 {
            clip.galley(at, g, tc);
        }
        if !ev.location.is_empty() && below.height() > room.y + 14.0 {
            draw_text(&clip, &ev.location, font(11.5), tc, below.with_min_y(below.top() + room.y), 1);
        }
        mark
    }

    /// Draws an event as a bar. Gives back where a task's circle is.
    fn draw_chip(&self, p: &Painter, rect: Rect, ev: &Event, rounded_l: bool, rounded_r: bool) -> Option<Rect> {
        let pal = self.pal;
        let base = self.ev_color(ev);
        let declined = ev.declined();
        let mut fill = if declined { pal.bg } else { base };
        if (ev.end < right_now() || ev.event_type == DONE) && !declined {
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
        let tc = if declined { base } else { theme::on_color(fill) };
        let clip = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let (mark, r) = draw_mark(&clip, ev, rect.shrink2(vec2(6.0, 0.0)), 15.0, rect.height(), tc);
        let mut label = ev.title_or_default();
        if !ev.all_day {
            label = format!("{}  {label}", fmt_time(&ev.start, self.settings.use_24h));
        }
        draw_fmt(&clip, &label, title_fmt(ev, bold(12.0), tc), r, 1, true);
        mark
    }

    /// Draws a timed event as a line (month view): its color, its time and its title. Gives back
    /// where a task's circle is.
    fn draw_line(&self, p: &Painter, r: Rect, e: &Event, hovered: bool, dragged: bool) -> Option<Rect> {
        let pal = self.pal;
        if hovered {
            p.rect_filled(r, 4, pal.hover);
        }
        let dim = e.end < right_now() || e.event_type == DONE || dragged;
        let col = if dim { theme::mix(self.ev_color(e), pal.bg, 0.4) } else { self.ev_color(e) };
        let c = pos2(r.left() + 8.0, r.center().y);
        let mark = mark_of(e);
        match mark {
            Some(m) => _ = p.text(c, Align2::CENTER_CENTER, m, font(11.5), col),
            None => _ = p.circle_filled(c, 4.0, col),
        }
        let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
        let time = clip.text(pos2(r.left() + 18.0, r.center().y), Align2::LEFT_CENTER, fmt_time(&e.start, self.settings.use_24h), font(12.0), pal.dim);
        let tc = if dim { pal.dim } else { pal.text };
        // (right after its time, also when it's in Hebrew)
        let x = time.right() + 5.0;
        let g = clip.layout_job(bidi::job(&clip, &e.title_or_default(), title_fmt(e, bold(12.0), tc), r.right() - 2.0 - x, 1));
        clip.galley(pos2(bidi::left_x(&g, x), r.center().y - g.size().y / 2.0), g, tc);
        mark.map(|_| Rect::from_center_size(c + vec2(0.0, 11.5 * theme::ICON_DOWN), vec2(16.0, 18.0)))
    }

    /// Makes a task's circle (at `mark`) something to click: it's done, or not after all.
    fn tick(&mut self, ui: &egui::Ui, ev: &Event, mark: Option<Rect>, salt: impl std::hash::Hash + std::fmt::Debug) {
        // (those that wait for their time aren't in Google Tasks yet)
        let Some(r) = mark.filter(|_| matches!(ev.event_type.as_str(), "task" | DONE)) else { return };
        let resp = ui.interact(r.expand(1.5), Id::unique(("tick", &ev.id, salt)), Sense::click());
        if resp.hovered() {
            ui.painter().circle_filled(r.center(), r.width().min(r.height()) / 2.0 + 1.0, self.pal.bg);
            theme::icon_in(ui.painter(), r.center(), icon::CHECK, 10.5, self.pal.accent);
        }
        let tip = if ev.event_type == DONE { "Mark uncompleted" } else { "Mark completed" };
        if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip).clicked() {
            self.actions.push(Action::Tick(ev.key()));
        }
    }

    /// What clicks on an event do, wherever it's drawn.
    fn event_clicks(&mut self, resp: &egui::Response, ev: &Event, r: Rect) {
        self.found_wanted(resp, ev, r);
        resp.context_menu(|ui| self.event_menu(ui, ev));
        if resp.clicked() {
            self.actions.push(Action::Popup(ev.key(), r));
        }
        if resp.double_clicked() {
            self.actions.push(Action::Edit(ev.key())); // opens the full editor
        }
    }

    /// "3 more" at `r`: true if it was clicked.
    fn more_button(&self, ui: &egui::Ui, r: Rect, n: usize, salt: impl std::hash::Hash + std::fmt::Debug) -> bool {
        let resp = ui.interact(r, Id::unique(("more", salt)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 4, self.pal.hover);
        }
        let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let text = |t: String| p.layout_no_wrap(t, bold(12.0), self.pal.text);
        // (in a narrow column only the number)
        let g = Some(text(format!("{n} more"))).filter(|g| g.size().x <= r.width() - 10.0).unwrap_or_else(|| text(format!("+{n}")));
        let x = if r.width() < 60.0 { r.center().x - g.size().x / 2.0 } else { r.left() + 8.0 };
        p.galley(pos2(x, r.center().y - g.size().y / 2.0), g, self.pal.text);
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    }

    /// Right-click menu on an empty place: something new on that day (at `minute`, or all day).
    fn empty_menu(&mut self, ui: &mut egui::Ui, day: NaiveDate, minute: Option<i64>, anchor: Rect) {
        ui.set_min_width(220.0);
        let at = minute.map(|m| format!(" at {}", fmt_minutes(m as u32, self.settings.use_24h))).unwrap_or_default();
        let (start, end) = match minute {
            Some(m) => (local_at(day, m), local_at(day, m + self.new_event_len())),
            None => (local_midnight(day), local_midnight(day + Duration::days(1))),
        };
        for (ic, what, task) in [(icon::CALENDAR, "event", false), (icon::TASK, "task", true)] {
            if ui.button(format!("{ic}   New {what}{at}")).clicked() {
                self.new_as_task = task;
                self.actions.push(Action::New { start, end, all_day: minute.is_none(), anchor, drag: true });
                ui.close();
            }
        }
        if minute.is_none() && self.cal(BIRTHDAYS_CAL).is_some() && ui.button(format!("{}   New birthday", icon::CAKE)).clicked() {
            self.new_birthday(day);
            ui.close();
        }
        if day >= self.today {
            self.plan_item(ui, day);
        }
    }

    /// Shows an event's full title and time when pointing at it, if its block cuts them off.
    /// `parts`: the texts in the block, their fonts and the width each has.
    fn full_text(&self, resp: egui::Response, p: &Painter, ev: &Event, parts: &[(String, FontId, f32)]) -> egui::Response {
        if !resp.hovered() || self.popup.is_some() || self.quick.is_some() || self.dragging() {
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

    /// Something is being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some() || self.day_drag.is_some() || self.create_drag.is_some() || self.create_days.is_some()
    }

    /// Esc while dragging: everything stays where it was.
    pub fn cancel_drag(&mut self, ctx: &egui::Context) {
        if self.dragging() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            (self.drag, self.day_drag, self.create_drag, self.create_days) = (None, None, None, None);
            ctx.stop_dragging();
        }
    }

    /// Begins to drag something by whole days.
    fn drag_by_days(&mut self, ui: &egui::Ui, resp: &egui::Response, e: &Event, day_at: impl Fn(Pos2) -> NaiveDate) {
        if resp.drag_started_by(PointerButton::Primary) && (e.id == DRAFT_ID || self.movable(e)) {
            if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                let d = day_at(o);
                self.day_drag = Some(DayDrag { key: e.key(), grab: d, cur: d, to: None });
                self.popup = None;
            }
        }
    }

    /// Ends a day-drag (month view / all-day strip) when the mouse is released.
    fn finish_day_drag(&mut self, ui: &egui::Ui) {
        if !ui.input(|i| i.pointer.any_released()) {
            return;
        }
        let Some(d) = self.day_drag.take() else { return };
        let days = (d.cur - d.grab).num_days();
        let draft = self.draft_event().filter(|_| d.key.1 == DRAFT_ID);
        match (d.to, draft) {
            (Some((start, end)), Some(_)) => self.set_draft_times(start, end, false),
            (Some((start, end)), None) => self.actions.push(Action::Reschedule { key: d.key, start, end, all_day: false }),
            (None, Some(e)) => self.set_draft_times(days_later(&e.start, days), days_later(&e.end, days), e.all_day),
            (None, None) if days != 0 => self.actions.push(Action::MoveDays { key: d.key, days }),
            _ => {}
        }
    }

    /// Dragging over empty days makes something on all of them. Gives back the first and the last
    /// one while that goes on.
    fn drag_over_days(&mut self, ui: &egui::Ui, resp: &egui::Response, day_at: impl Fn(Pos2) -> NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        if resp.drag_started_by(PointerButton::Primary) {
            let from = ui.input(|i| i.pointer.press_origin()).map(&day_at);
            self.create_days = from.map(|d| (d, d));
            self.popup = None;
        }
        let (from, to) = self.create_days.as_mut()?;
        if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
            *to = day_at(pos);
        }
        Some((*from.min(to), *from.max(to)))
    }

    /// Something new on these days, once the mouse is released.
    fn finish_days(&mut self, ui: &egui::Ui, (a, b): (NaiveDate, NaiveDate), anchor: Rect) {
        if ui.input(|i| i.pointer.any_released()) {
            self.create_days = None;
            self.actions.push(Action::New { start: local_midnight(a), end: local_midnight(b + Duration::days(1)), all_day: true, anchor, drag: true });
        }
    }

    /// The right-click menu of empty days. (`cell`: where a day is on screen.)
    fn days_menu(&mut self, resp: &egui::Response, day_at: impl Fn(Pos2) -> NaiveDate, cell: impl Fn(NaiveDate) -> Rect, p: &Painter) {
        if resp.secondary_clicked() {
            self.menu_slot = resp.interact_pointer_pos().map(|pos| (day_at(pos), None));
        }
        let mut open = false;
        resp.context_menu(|ui| {
            open = true;
            if let Some((day, None)) = self.menu_slot {
                self.empty_menu(ui, day, None, cell(day));
            }
        });
        if let Some((day, None)) = self.menu_slot {
            if open {
                p.rect_stroke(cell(day).shrink(1.0), 5, Stroke::new(1.5, self.pal.accent), StrokeKind::Inside);
            } else {
                self.menu_slot = None;
            }
        }
    }

    /// The mouse wheel over the month view goes to the next or previous month. In the views with
    /// hours (`sideways`) the wheel does that with Shift, or a sideways swipe on a touchpad. One
    /// step at a time, so a swipe doesn't race through the year.
    fn wheel_step(&mut self, ui: &egui::Ui, area: Rect, sideways: bool) {
        let covered = self.popup.is_some() || self.quick.is_some() || self.modal.is_some() || self.day_list.is_some() || self.dragging();
        if covered || !ui.rect_contains_pointer(area) {
            self.wheel_acc = 0.0;
            return;
        }
        let (mut x, mut y) = (0.0, 0.0);
        ui.input(|i| {
            for e in &i.events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    let k = match unit {
                        _ if modifiers.ctrl => 0.0,
                        egui::MouseWheelUnit::Point => 1.0 / 50.0,
                        egui::MouseWheelUnit::Line => 1.0,
                        egui::MouseWheelUnit::Page => 3.0,
                    };
                    let d = if modifiers.shift { vec2(delta.x + delta.y, 0.0) } else { *delta };
                    (x, y) = (x + d.x * k, y + d.y * k);
                }
            }
        });
        let (along, across, enough, pause) = if sideways { (x, y, 1.0, 350) } else { (y, x, 0.9, 250) };
        if along == 0.0 && across == 0.0 {
            return;
        }
        let now = std::time::Instant::now();
        let same_flick = self.wheel_at.is_some_and(|t| now.duration_since(t).as_millis() < pause);
        if same_flick || across.abs() > along.abs() {
            self.wheel_acc = 0.0;
            return;
        }
        self.wheel_acc += along;
        if self.wheel_acc.abs() >= enough {
            self.step(if self.wheel_acc > 0.0 { -1 } else { 1 });
            self.wheel_acc = 0.0;
            self.wheel_at = Some(now);
            ui.ctx().request_repaint();
        }
    }

    // ------------------------------------------------------------------ day / week / 4 days

    /// Width of the hours column, wider when it also shows the secondary time zone.
    fn gutter(&self) -> f32 {
        if self.settings.second_tz.as_deref().and_then(crate::tz::find_iana).is_some() { GUTTER + SECOND_COL } else { GUTTER }
    }

    pub fn time_grid(&mut self, ui: &mut egui::Ui, days: &[NaiveDate]) {
        if days.is_empty() {
            return;
        }
        let pal = self.pal;
        let n = days.len();
        let (first, last) = (days[0], days[n - 1]);
        // (a draft is in the first row, so it's always there to see)
        let mut events: Vec<Event> = self.draft_event().filter(|e| e.is_long()).into_iter().collect();
        events.extend(self.events_between(first, last));
        let full = ui.available_rect_before_wrap();
        self.wheel_step(ui, full, true);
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
                format!("W{}", week_nr(first, self.settings.week_starts_monday)),
                font(11.0),
                pal.dim,
            );
        }
        for (i, d) in days.iter().enumerate() {
            let cx = if n == 1 { col_x(i) + 32.0 } else { col_x(i) + col_w / 2.0 };
            let today = *d == self.today;
            p.text(pos2(cx, hdr.top() + 14.0), Align2::CENTER_CENTER, weekday_short(*d), bold(11.0), if today { pal.accent } else { pal.dim });
            let c = pos2(cx, hdr.top() + 46.0);
            let at = Rect::from_center_size(c, vec2(46.0, 46.0));
            let r = ui.interact(at, Id::unique(("hdr", *d)), Sense::click());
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
            r.context_menu(|ui| self.empty_menu(ui, *d, None, at));
        }

        // ---- all-day strip: the first few rows, or as many as fit once it's opened
        let placed = strip_rows(&events, days);
        let rows = placed.iter().map(|x| x.1 + 1).max().unwrap_or(1);
        let row_h = 24.0;
        let most = ((full.height() * 0.45 / row_h) as usize).max(STRIP_ROWS);
        let (few, many) = (rows.min(STRIP_ROWS), rows.min(most));
        let t = ui.ctx().animate_bool_with_time(Id::unique("strip_open"), self.strip_open, crate::anim::DUR);
        let strip_h = egui::lerp(few as f32..=many as f32, t) * row_h + 8.0;
        let (strip, _) = ui.allocate_exact_size(vec2(full.width(), strip_h), Sense::hover());
        let strip_resp = ui.interact(strip.with_min_x(col_x(0)), Id::unique("strip"), Sense::click_and_drag());
        let sp = p.with_clip_rect(strip.intersect(p.clip_rect()));
        let tz = right_now().format("GMT%:z").to_string().replace(":00", "");
        p.text(pos2(strip.left() + gutter - 10.0, strip.top() + 12.0), Align2::RIGHT_CENTER, tz, font(10.0), pal.dim);
        if let Some((z, diff)) = self.second_zone(first) {
            let here = local_at(first, 12 * 60).offset().local_minus_utc() as i64 / 60;
            let resp = ui.interact(Rect::from_min_size(pos2(strip.left(), strip.top() + 2.0), vec2(gutter / 2.0, 20.0)), Id::unique("tz2_label"), Sense::hover());
            p.text(pos2(strip.left() + gutter - SECOND_COL, strip.top() + 12.0), Align2::RIGHT_CENTER, crate::tz::gmt_label(here + diff), font(10.0), pal.dim);
            resp.on_hover_text(&z.display);
        }
        if rows > STRIP_ROWS {
            let r = Rect::from_center_size(pos2(strip.left() + gutter - 22.0, strip.bottom() - 16.0), vec2(26.0, 24.0));
            let resp = ui.interact(r, Id::unique("strip_arrow"), Sense::click());
            if resp.hovered() {
                p.rect_filled(r, 12, pal.hover);
            }
            theme::icon_in(&p, r.center(), if self.strip_open { icon::UP } else { icon::DOWN }, 10.0, pal.dim);
            if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(if self.strip_open { "Show fewer all-day events" } else { "Show all all-day events" }).clicked() {
                self.strip_open = !self.strip_open;
            }
        }
        for i in 0..n {
            p.vline(col_x(i), strip.top()..=strip.bottom(), Stroke::new(1.0, pal.line));
        }
        let day_at = |pos: Pos2| days[(((pos.x - col_x(0)) / col_w).floor().max(0.0) as usize).min(n - 1)];
        let bar = |row: usize, a: usize, b: usize| {
            let top = strip.top() + 4.0 + row as f32 * row_h;
            Rect::from_min_max(pos2(col_x(a) + 2.0, top), pos2(col_x(b + 1) - 8.0, top + row_h - 2.0))
        };
        // the last row is for "3 more", in the columns that have more than there's room for
        let room = if self.strip_open { many } else { few };
        let deepest: Vec<usize> = (0..n).map(|i| placed.iter().filter(|x| x.2 <= i && i <= x.3).map(|x| x.1 + 1).max().unwrap_or(0)).collect();
        let fits = |row: usize, a: usize, b: usize| row + 1 < room || row + 1 == room && deepest[a..=b].iter().all(|d| *d <= room);
        let pos = ui.input(|i| i.pointer.latest_pos());
        for &(k, row, i0, i1) in placed.iter().filter(|x| fits(x.1, x.2, x.3)) {
            let e = &events[k];
            let r = bar(row, i0, i1);
            let dragged = self.day_drag.as_ref().is_some_and(|d| d.key == e.key());
            let mut mark = None;
            if dragged {
                sp.rect_filled(r, 4, theme::mix(self.ev_color(e), pal.bg, 0.65));
            } else {
                mark = self.draw_chip(&sp, r, e, e.start_date() >= days[i0], e.last_date() <= days[i1]);
            }
            let draft = e.id == DRAFT_ID;
            let resp = ui.interact(r, Id::unique(("allday", &e.cal_id, &e.id)), if draft || self.movable(e) { Sense::click_and_drag() } else { Sense::click() });
            self.drag_by_days(ui, &resp, e, day_at);
            if draft {
                self.set_draft_anchor(r);
                resp.on_hover_cursor(CursorIcon::Grab);
                continue;
            }
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            let resp = self.full_text(resp, &p, e, &[(e.title_or_default(), bold(12.0), r.width() - if mark.is_some() { 27.0 } else { 12.0 })]);
            self.event_clicks(&resp, e, r);
            self.tick(ui, e, mark, "strip");
        }
        for (i, d) in days.iter().enumerate().filter(|x| deepest[x.0] > room) {
            let hidden = placed.iter().filter(|x| x.2 <= i && i <= x.3 && !fits(x.1, x.2, x.3)).count();
            let r = bar(room - 1, i, i);
            if self.more_button(ui, r, hidden, ("strip", i)) {
                if self.strip_open {
                    self.actions.push(Action::ShowDay(*d, r));
                }
                self.strip_open = true;
            }
        }

        // ---- something is dragged by whole days; one on a single day can go into the hours, too
        let mut into = None;
        if let (Some(dd), Some(pos)) = (self.day_drag.as_mut(), pos) {
            if let Some(e) = events.iter().find(|e| e.key() == dd.key) {
                (dd.cur, dd.to) = (day_at(pos), None);
                let shift = Duration::days((dd.cur - dd.grab).num_days());
                if pos.y > strip.bottom() && e.all_day && e.start_date() == e.last_date() {
                    into = Some(e);
                } else {
                    let (s, l) = (e.start_date() + shift, e.last_date() + shift);
                    if let (Some(a), Some(b)) = (days.iter().position(|d| *d >= s), days.iter().rposition(|d| *d <= l)) {
                        if a <= b {
                            self.draw_chip(&p, bar(0, a, b), e, true, true);
                        }
                    }
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        }
        // ...and something from the hours can be put on a whole day
        if let (Some(d), Some(pos)) = (self.drag.as_mut().filter(|d| d.mode == DragMode::Move), pos) {
            d.to_day = (pos.y < strip.bottom()).then(|| day_at(pos));
        }
        if let Some((day, key)) = self.drag.as_ref().and_then(|d| Some((d.to_day?, &d.key))) {
            let i = days.iter().position(|d| *d == day).unwrap_or(0);
            if let Some(e) = events.iter().find(|e| e.key() == *key).cloned().or_else(|| self.draft_event()) {
                let ghost = Event { all_day: true, start: local_midnight(day), end: local_midnight(day + Duration::days(1)), ..e };
                self.draw_chip(&p, bar(0, i, i), &ghost, true, true);
            }
        }

        if let Some((a, b)) = self.drag_over_days(ui, &strip_resp, day_at) {
            let at = |d: NaiveDate| days.iter().position(|x| *x == d).unwrap_or(0);
            let r = bar(0, at(a), at(b));
            p.rect_filled(r, 4, pal.accent);
            draw_text_centered(&p.with_clip_rect(r), "(No title)", bold(12.0), pal.on_accent, r.shrink2(vec2(6.0, 0.0)));
            self.finish_days(ui, (a, b), r);
        }
        if let Some(pos) = strip_resp.interact_pointer_pos().filter(|_| strip_resp.clicked() && self.day_list.is_none()) {
            let d = day_at(pos);
            self.actions.push(Action::New { start: local_midnight(d), end: local_midnight(d + Duration::days(1)), all_day: true, anchor: Rect::from_center_size(pos, vec2(8.0, 8.0)), drag: false });
        }
        let whole = |d: NaiveDate| {
            let i = days.iter().position(|x| *x == d).unwrap_or(0);
            Rect::from_min_max(pos2(col_x(i), strip.top()), pos2(col_x(i + 1), strip.bottom()))
        };
        self.days_menu(&strip_resp, day_at, whole, &p);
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
            let m = if days.contains(&self.today) { minute_of_day(&right_now()) as f32 / 60.0 - 2.0 } else { 7.0 };
            let end = (24.0 * hh + 8.0 - grid.height()).max(0.0);
            sa = sa.vertical_scroll_offset((m.max(0.0) * hh).min(end));
        } else if let Some(pos) = zoom_at {
            // keep the time under the mouse where it is
            let y = pos.y - grid.top();
            sa = sa.vertical_scroll_offset(((self.grid_offset + y - 4.0) * hh / old_hh + 4.0 - y).max(0.0));
        }
        let out = sa.show(ui, |ui| self.grid_body(ui, days, &events, col_w, into));
        let at = out.state.clamped_offset().y;
        if at != self.grid_offset {
            // (with fewer all-day events there's room for more hours: it's drawn there next time)
            ui.ctx().request_repaint();
        }
        self.grid_offset = at;
        self.finish_day_drag(ui);
    }

    /// Near the top or bottom edge, dragging scrolls the hours.
    fn scroll_at_edge(ui: &mut egui::Ui, pos: Pos2) {
        let (view, zone) = (ui.clip_rect(), 28.0);
        let over = (pos.y - view.bottom() + zone).max(0.0) - (view.top() + zone - pos.y).max(0.0);
        // (not when it's dragged sideways from a place near the edge)
        let there = ui.input(|i| i.pointer.press_origin()).is_none_or(|o| (pos.y - o.y) * over > 0.0);
        if there {
            let dt = ui.input(|i| i.stable_dt).min(0.05);
            ui.scroll_with_delta_animation(vec2(0.0, -over.clamp(-60.0, 60.0) * 12.0 * dt), egui::style::ScrollAnimation::none());
            ui.ctx().request_repaint();
        }
    }

    /// The hours and what's in them. `into`: an all-day event that's dragged over them.
    fn grid_body(&mut self, ui: &mut egui::Ui, days: &[NaiveDate], events: &[Event], col_w: f32, into: Option<&Event>) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let n = days.len();
        let hh = self.settings.hour_height;
        let total_h = 24.0 * hh;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), total_h + 8.0), Sense::hover());
        let top = rect.top() + 4.0;
        let left = rect.left();
        let gutter = self.gutter();
        let bg = ui.interact(rect.with_min_x(left + gutter), Id::unique("grid_empty"), Sense::click_and_drag());
        let col_x = |i: usize| left + gutter + i as f32 * col_w;
        let second = self.second_zone(days[0]).map(|(_, diff)| diff);
        let p = ui.painter().clone();

        let today_col = days.iter().position(|d| *d == self.today);
        let now_y = top + minute_of_day(&right_now()) as f32 / 60.0 * hh;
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
            (i, ((pos.y - top) / hh * 60.0).clamp(0.0, 1439.0) as i64)
        };
        let y_of = |m: i64| top + m.min(1440) as f32 / 60.0 * hh;
        // a block as wide as its column, from one minute of the day to another
        let block = |i: usize, s: i64, e: i64| Rect::from_min_max(pos2(col_x(i) + 1.0, y_of(s) + 1.0), pos2(col_x(i) + col_w - 10.0, y_of(e).max(y_of(s) + 18.0) - 1.0));
        let len = self.new_event_len();
        let mouse = ui.input(|i| i.pointer.latest_pos());
        let released = ui.input(|i| i.pointer.any_released());

        // ---- where a click would make an event: a faint outline with its time
        let idle = !self.dragging() && self.popup.is_none() && self.quick.is_none() && self.menu_slot.is_none() && self.day_list.is_none();
        if let Some(pos) = bg.hover_pos().filter(|_| idle && col_w > 40.0) {
            let (i, m) = pos_to(pos);
            let s = floor_to(m, 30);
            let r = block(i, s, s + len);
            p.rect(r, 5, theme::mix(pal.bg, pal.accent, 0.06), Stroke::new(1.0, theme::mix(pal.bg, pal.accent, 0.35)), StrokeKind::Inside);
            let t = format!("+  {}", fmt_minutes(s as u32, h24));
            p.with_clip_rect(r.intersect(p.clip_rect())).text(pos2(r.left() + 6.0, r.top() + 3.0), Align2::LEFT_TOP, t, font(11.0), theme::mix(pal.bg, pal.accent, 0.8));
        }

        // ---- timed events
        let min_len = (11.0f32 * 60.0 / hh).ceil() as i64; // (less high than that can't be read)
        let mut segs: Vec<Seg> = vec![];
        for (day, d) in days.iter().enumerate() {
            let on_day = |(ev, x): (usize, &Event)| day_piece(x, *d).map(|(s, e)| Seg { ev, day, s, e, col: 0, ncols: 1, span: 1 });
            let mut of_day: Vec<Seg> = events.iter().enumerate().filter(|x| !x.1.is_long()).filter_map(on_day).collect();
            layout_columns(&mut of_day, min_len);
            segs.extend(of_day);
        }

        let dragged = self.drag.as_ref().map(|d| d.key.clone());
        for sg in &segs {
            let ev = &events[sg.ev];
            let sub_w = (col_w - 12.0) / sg.ncols as f32;
            let x0 = col_x(sg.day) + 1.0 + sg.col as f32 * sub_w;
            let whole = block(sg.day, sg.s, sg.e);
            // (short ones are drawn a bit higher than they are, if nothing comes right after them)
            let under = |x: &&Seg| x.day == sg.day && x.s >= sg.e && x.col < sg.col + sg.span && x.col + x.span > sg.col;
            let next = segs.iter().filter(under).map(|x| x.s).min().map_or(f32::INFINITY, |s| y_of(s.max(sg.s + min_len)) - 1.0);
            let r = Rect::from_min_max(pos2(x0, whole.top()), pos2(x0 + sub_w * sg.span as f32 - 1.0, whole.bottom().min(next)));
            let mark = self.draw_event_block(&p, r, ev, dragged.as_ref() == Some(&ev.key()), false);

            let movable = self.movable(ev);
            let resp = ui.interact(r, Id::unique(("seg", &ev.cal_id, &ev.id, sg.day)), if movable { Sense::click_and_drag() } else { Sense::click() });
            let modes = Edges::of(ev, days[sg.day], r, movable && ev.cal_id != TASKS_CAL); // (tasks have no length)
            if resp.hovered() && !self.dragging() {
                modes.grips(&p, r, self.ev_color(ev));
            }
            let resp = match resp.hover_pos().map(|h| modes.at(h.y, r)) {
                Some(DragMode::Resize | DragMode::ResizeTop) => resp.on_hover_cursor(CursorIcon::ResizeVertical),
                _ => resp.on_hover_cursor(CursorIcon::PointingHand),
            };
            let w = r.width() - 2.0 * block_pad(r.width()) - if mark.is_some() { 15.0 } else { 0.0 };
            let title = ev.title_or_default();
            let parts = if r.height() < 34.0 {
                vec![(format!("{title}, {}", fmt_time(&ev.start, h24)), bold(block_size(r.height())), w)]
            } else {
                let rows = ((r.height() - 20.0) / 16.0).floor().clamp(1.0, 4.0);
                // wrapped lines break at words, so they hold a bit less than their full width
                let room = if rows > 1.0 { w * rows * 0.85 } else { w };
                vec![(title, bold(12.0), room), (fmt_time_range(&ev.start, &ev.end, h24), font(11.5), w)]
            };
            let resp = self.full_text(resp, &p, ev, &parts);
            self.event_clicks(&resp, ev, r);
            self.start_drag(ui, &resp, ev, &modes, r, |o| {
                let (i, m) = pos_to(o);
                m - clock(&ev.start, days[i])
            });
            self.tick(ui, ev, mark, sg.day);
        }

        // ---- the draft of a new event (quick create): move it or stretch either edge
        let draft = self.draft_event().filter(|e| !e.is_long());
        if let Some(ev) = draft.as_ref().filter(|_| self.drag.is_none()) {
            for (i, day) in days.iter().enumerate() {
                let Some((s, e)) = day_piece(ev, *day) else { continue };
                let r = block(i, s, e);
                self.draw_event_block(&p, r, ev, false, false);
                if let Some(q) = self.quick.as_mut().filter(|q| q.reveal) {
                    q.reveal = false;
                    ui.scroll_to_rect(r.expand(20.0), None);
                }
                let modes = Edges::of(ev, *day, r, ev.cal_id != TASKS_CAL);
                modes.grips(&p, r, self.ev_color(ev));
                self.set_draft_anchor(r);
                let resp = ui.interact(r, Id::unique(("draft", i)), Sense::click_and_drag());
                let mode = modes.at(resp.hover_pos().map_or(r.center().y, |h| h.y), r);
                let resp = resp.on_hover_cursor(if mode == DragMode::Move { CursorIcon::Grab } else { CursorIcon::ResizeVertical });
                self.start_drag(ui, &resp, ev, &modes, r, |o| {
                    let (i, m) = pos_to(o);
                    m - clock(&ev.start, days[i])
                });
            }
        }

        // ---- drag in progress: move / resize
        if let Some(mut d) = self.drag.take() {
            if let Some(pos) = mouse.filter(|_| d.to_day.is_none()) {
                Self::scroll_at_edge(ui, pos);
                let (i, m) = pos_to(pos);
                let least = (d.orig_end - d.orig_start).min(Duration::minutes(15));
                match d.mode {
                    DragMode::Move => {
                        d.new_start = local_at(days[i], moved_to(m - d.grab_offset_min, minute_of_day(&d.orig_start) as i64));
                        d.new_end = d.new_start + (d.orig_end - d.orig_start);
                    }
                    DragMode::Resize => d.new_end = local_at(days[i], closest(m, clock(&d.orig_end, days[i]))).max(d.orig_start + least),
                    DragMode::ResizeTop => d.new_start = local_at(days[i], closest(m, clock(&d.orig_start, days[i]))).min(d.orig_end - least),
                }
            }
            if let Some(ev) = events.iter().chain(&draft).find(|e| e.key() == d.key && d.to_day.is_none()) {
                let ghost = Event { start: d.new_start, end: d.new_end, ..ev.clone() };
                for (i, day) in days.iter().enumerate() {
                    if let Some((s, e)) = day_piece(&ghost, *day) {
                        self.draw_event_block(&p, block(i, s, e), &ghost, false, true);
                    }
                }
            }
            if released {
                let (start, end) = d.to_day.map_or((d.new_start, d.new_end), |day| (local_midnight(day), local_midnight(day + Duration::days(1))));
                let all_day = d.to_day.is_some();
                if d.key.1 == DRAFT_ID {
                    self.set_draft_times(start, end, all_day);
                } else if all_day || (start, end) != (d.orig_start, d.orig_end) {
                    self.actions.push(Action::Reschedule { key: d.key, start, end, all_day });
                }
            } else {
                ui.ctx().set_cursor_icon(if d.mode == DragMode::Move { CursorIcon::Grabbing } else { CursorIcon::ResizeVertical });
                self.drag = Some(d);
            }
        }

        // ---- an all-day event on its way into the hours
        if let (Some(ev), Some(pos)) = (into, mouse) {
            Self::scroll_at_edge(ui, pos);
            let (i, m) = pos_to(pos);
            let s = floor_to(m, 15);
            let len = if ev.cal_id == TASKS_CAL { 30 } else { len };
            let ghost = Event { all_day: false, start: local_at(days[i], s), end: local_at(days[i], s + len), ..ev.clone() };
            self.draw_event_block(&p, block(i, s, s + len), &ghost, false, true);
            self.day_drag.iter_mut().for_each(|d| d.to = Some((ghost.start, ghost.end)));
        }

        // ---- create by click or drag on empty space
        if bg.drag_started_by(PointerButton::Primary) && self.drag.is_none() {
            if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                let (i, m) = pos_to(o);
                self.create_drag = Some(CreateDrag { day: days[i], a: m, b: m });
                self.popup = None;
            }
        }
        if let Some(cd) = &mut self.create_drag {
            if let Some(pos) = mouse {
                Self::scroll_at_edge(ui, pos);
                cd.b = pos_to(pos).1;
            }
            let (day, (s, e)) = (cd.day, dragged_out(cd.a, cd.b));
            let mut anchor = Rect::NOTHING;
            if let Some(i) = days.iter().position(|x| *x == day) {
                let r = block(i, s, e);
                anchor = r;
                p.rect_filled(r, 5, pal.accent);
                let label = format!("(No title)\n{}", fmt_time_range(&local_at(day, s), &local_at(day, e), h24));
                draw_text(&p.with_clip_rect(r.intersect(p.clip_rect())), &label, bold(12.0), pal.on_accent, r.shrink2(vec2(6.0, 2.0)), 2);
            }
            if released {
                self.create_drag = None;
                self.actions.push(Action::New { start: local_at(day, s), end: local_at(day, e), all_day: false, anchor, drag: true });
            }
        }
        if let Some(pos) = bg.interact_pointer_pos().filter(|_| bg.clicked() && self.day_list.is_none()) {
            let (i, m) = pos_to(pos);
            let s = floor_to(m, 30);
            let anchor = Rect::from_center_size(pos, vec2(8.0, 8.0));
            self.actions.push(Action::New { start: local_at(days[i], s), end: local_at(days[i], s + len), all_day: false, anchor, drag: false });
        }

        // ---- right-click on empty space: make an event or a task there
        if let Some(pos) = bg.interact_pointer_pos().filter(|_| bg.secondary_clicked()) {
            let (i, m) = pos_to(pos);
            self.menu_slot = Some((days[i], Some(floor_to(m, 30))));
        }
        let mut menu_open = false;
        bg.context_menu(|ui| {
            menu_open = true;
            if let Some((day, Some(s))) = self.menu_slot {
                let anchor = days.iter().position(|d| *d == day).map_or(Rect::NOTHING, |i| block(i, s, s + len));
                self.empty_menu(ui, day, Some(s), anchor);
            }
        });
        if let Some((day, Some(s))) = self.menu_slot {
            // keep showing which slot the menu is for
            match days.iter().position(|d| *d == day).filter(|_| menu_open) {
                Some(i) => _ = p.rect_stroke(block(i, s, s + len), 5, Stroke::new(1.5, pal.accent), StrokeKind::Inside),
                None => self.menu_slot = None,
            }
        }

        // ---- current time line, and the time in the hours column
        if let Some(i) = today_col {
            let y = now_y;
            p.hline(col_x(i)..=col_x(i) + col_w, y, Stroke::new(2.0, pal.now));
            p.circle_filled(pos2(col_x(i), y), 6.0, pal.now);
            let g = p.layout_no_wrap(fmt_time(&right_now(), h24).to_uppercase(), bold(10.5), Color32::WHITE);
            let pill = Rect::from_min_size(pos2(left + gutter - 12.0 - g.size().x - 10.0, y - 9.0), vec2(g.size().x + 10.0, 18.0));
            p.rect_filled(pill, 9, pal.now);
            p.galley(pos2(pill.left() + 5.0, y - g.size().y / 2.0), g, Color32::WHITE);
        }
    }

    /// Begins to move or stretch a block at `r`. (`grab`: how many minutes after its start that
    /// place is.)
    fn start_drag(&mut self, ui: &egui::Ui, resp: &egui::Response, ev: &Event, modes: &Edges, r: Rect, grab: impl Fn(Pos2) -> i64) {
        if !resp.drag_started_by(PointerButton::Primary) || self.drag.is_some() {
            return;
        }
        if let Some(o) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) {
            self.drag = Some(DragState {
                key: ev.key(),
                mode: modes.at(o.y, r),
                orig_start: ev.start,
                orig_end: ev.end,
                grab_offset_min: grab(o),
                new_start: ev.start,
                new_end: ev.end,
                to_day: None,
            });
            self.popup = None;
        }
    }

    // ------------------------------------------------------------------ month

    pub fn month_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        // the month, or the custom view's weeks (no month to fade the other days of)
        let monday = self.settings.week_starts_monday;
        let (gs, weeks, cur_month) = if self.custom_weeks() {
            (week_start(self.cursor, monday), self.custom_len() as usize / 7, None)
        } else {
            let (gs, weeks) = self.month_grid();
            (gs, weeks, Some(self.cursor.month()))
        };
        // the columns: which days of a week (counted from its first one) there are
        let cols: Vec<i64> = (0..7).filter(|i| self.shows(gs + Duration::days(*i))).collect();
        let n = cols.len();
        // (a draft comes first, so it's never one of the "3 more")
        let mut events: Vec<Event> = self.draft_event().into_iter().collect();
        events.extend(self.events_between(gs, gs + Duration::days(weeks as i64 * 7 - 1)));
        let full = ui.available_rect_before_wrap();
        self.wheel_step(ui, full, false);
        let bg = ui.allocate_rect(full, Sense::click_and_drag());
        let p = ui.painter().clone();
        let hdr_h = 26.0;
        let cell_w = full.width() / n as f32;
        let cell_h = (full.height() - hdr_h) / weeks as f32;
        let slot_h = 22.0;
        let label_h = 30.0;
        let max_slots = (((cell_h - label_h - 4.0) / slot_h).floor() as usize).max(1);
        let date_at = |pos: Pos2| -> NaiveDate {
            let i = (((pos.x - full.left()) / cell_w).floor().max(0.0) as usize).min(n - 1);
            let w = (((pos.y - full.top() - hdr_h) / cell_h).floor().max(0.0) as usize).min(weeks - 1);
            gs + Duration::days(w as i64 * 7 + cols[i])
        };
        // (one that isn't shown would be before the next one that is)
        let cell_of = |d: NaiveDate| {
            let k = (d - gs).num_days();
            let i = cols.partition_point(|c| *c < k.rem_euclid(7)).min(n - 1);
            Rect::from_min_size(pos2(full.left() + i as f32 * cell_w, full.top() + hdr_h + k.div_euclid(7) as f32 * cell_h), vec2(cell_w, cell_h))
        };
        let shown = |a: NaiveDate, b: NaiveDate| {
            let days: Vec<NaiveDate> = (0..weeks as i64).flat_map(|w| cols.iter().map(move |c| gs + Duration::days(w * 7 + c))).filter(|d| (a..=b).contains(d)).collect();
            days
        };

        for (i, c) in cols.iter().enumerate() {
            let d = gs + Duration::days(*c);
            p.text(pos2(full.left() + cell_w * (i as f32 + 0.5), full.top() + hdr_h / 2.0 + 2.0), Align2::CENTER_CENTER, weekday_short(d), bold(11.0), pal.dim);
        }
        for w in 0..weeks {
            let y = full.top() + hdr_h + w as f32 * cell_h;
            p.hline(full.left()..=full.right(), y, Stroke::new(1.0, pal.line));
        }
        for i in 1..n {
            let x = full.left() + i as f32 * cell_w;
            p.vline(x, full.top() + hdr_h..=full.bottom(), Stroke::new(1.0, pal.line));
        }

        // the days something is dragged to, or over
        let mut over = None;
        if let (Some(dd), Some(pos)) = (self.day_drag.as_mut(), ui.input(|i| i.pointer.latest_pos())) {
            if let Some(e) = events.iter().find(|e| e.key() == dd.key) {
                (dd.cur, dd.to) = (date_at(pos), None);
                let shift = Duration::days((dd.cur - dd.grab).num_days());
                over = Some((e.start_date() + shift, e.last_date() + shift));
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        }
        let new = self.drag_over_days(ui, &bg, date_at);
        if let Some((a, b)) = over.or(new) {
            for d in shown(a, b) {
                p.rect_filled(cell_of(d).shrink(1.0), 0, theme::mix(pal.accent_soft, pal.bg, 0.4));
            }
        }
        if let Some(days) = new {
            self.finish_days(ui, days, cell_of(days.1));
        }
        self.finish_day_drag(ui);

        for w in 0..weeks {
            let ws = gs + Duration::days(w as i64 * 7);
            let day = |i: usize| ws + Duration::days(cols[i]);
            let cell = |i: usize| cell_of(day(i));
            let row_top = cell(0).top();
            if self.settings.week_numbers {
                p.text(pos2(cell(0).left() + 6.0, row_top + 15.0), Align2::LEFT_CENTER, week_nr(ws, monday).to_string(), font(10.0), pal.dim);
            }

            let mut taken: Vec<[bool; 7]> = vec![];
            let mut items: Vec<(usize, usize, usize, usize)> = vec![];
            for (k, e) in events.iter().enumerate() {
                // (one that goes on for a few hours after midnight is only where it starts)
                let (a, b) = (e.start_date(), if e.is_long() { e.last_date() } else { e.start_date() });
                // the first and the last column it's in
                let (Some(i0), Some(i1)) = ((0..n).find(|i| day(*i) >= a), (0..n).rfind(|i| day(*i) <= b)) else { continue };
                if i0 > i1 {
                    continue;
                }
                let slot = taken.iter().position(|t| !t[i0..=i1].contains(&true)).unwrap_or_else(|| {
                    taken.push([false; 7]);
                    taken.len() - 1
                });
                taken[slot][i0..=i1].fill(true);
                items.push((k, slot, i0, i1));
            }
            let mut limit = [max_slots; 7];
            let mut hidden = [0usize; 7];
            for i in 0..n {
                if taken.iter().rposition(|o| o[i]).is_some_and(|deepest| deepest >= max_slots) {
                    limit[i] = max_slots - 1;
                    hidden[i] = items.iter().filter(|(_, s, a, b)| *s >= limit[i] && *a <= i && i <= *b).count();
                }
            }

            for i in 0..n {
                let d = day(i);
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
                resp.context_menu(|ui| self.empty_menu(ui, d, None, r));
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    self.actions.push(Action::GoDay(d));
                }
            }

            for &(k, slot, i0, i1) in &items {
                let e = &events[k];
                let y = row_top + label_h + slot as f32 * slot_h;
                let dragged = self.day_drag.as_ref().is_some_and(|d| d.key == e.key());
                let draft = e.id == DRAFT_ID;
                let mut i = i0;
                while i <= i1 {
                    if slot >= limit[i] {
                        i += 1;
                        continue;
                    }
                    let mut j = i;
                    while j < i1 && slot < limit[j + 1] {
                        j += 1;
                    }
                    let r = Rect::from_min_max(pos2(cell(i).left() + 4.0, y), pos2(cell(j).right() - 4.0, y + slot_h - 2.0));
                    let mark = if !e.is_long() {
                        self.draw_line(&p, r, e, ui.rect_contains_pointer(r), dragged)
                    } else if dragged {
                        p.rect_filled(r, 4, theme::mix(self.ev_color(e), pal.bg, 0.65));
                        None
                    } else {
                        self.draw_chip(&p, r, e, i == i0 && e.start_date() >= day(i0), j == i1 && e.last_date() <= day(i1))
                    };
                    let resp = ui.interact(r, Id::unique(("mchip", &e.cal_id, &e.id, w, i)), if draft || self.movable(e) { Sense::click_and_drag() } else { Sense::click() });
                    self.drag_by_days(ui, &resp, e, date_at);
                    i = j + 1;
                    if draft {
                        self.set_draft_anchor(r);
                        resp.on_hover_cursor(CursorIcon::Grab);
                        continue;
                    }
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let before = match (e.is_long(), mark) {
                        (true, None) => 12.0,
                        (true, _) => 27.0,
                        _ => 25.0 + p.layout_no_wrap(fmt_time(&e.start, self.settings.use_24h), font(12.0), pal.dim).size().x,
                    };
                    let resp = self.full_text(resp, &p, e, &[(e.title_or_default(), bold(12.0), r.width() - before)]);
                    self.event_clicks(&resp, e, r);
                    self.tick(ui, e, mark, ("month", w, j));
                }
            }
            for i in (0..n).filter(|i| hidden[*i] > 0) {
                let y = row_top + label_h + limit[i] as f32 * slot_h;
                let r = Rect::from_min_max(pos2(cell(i).left() + 4.0, y), pos2(cell(i).right() - 4.0, y + slot_h - 2.0));
                if self.more_button(ui, r, hidden[i], ("month", w, i)) {
                    self.actions.push(Action::ShowDay(day(i), cell(i)));
                }
            }
        }

        if let Some(pos) = bg.interact_pointer_pos().filter(|pos| bg.clicked() && pos.y > full.top() + hdr_h && self.day_list.is_none()) {
            let d = date_at(pos);
            self.actions.push(Action::New { start: local_midnight(d), end: local_midnight(d + Duration::days(1)), all_day: true, anchor: Rect::from_center_size(pos, vec2(8.0, 8.0)), drag: false });
        }
        self.days_menu(&bg, date_at, cell_of, &p);
    }

    /// Everything on one day, in a small window over that day ("3 more").
    pub fn day_list_ui(&mut self, ctx: &egui::Context) {
        let Some(l) = self.day_list.take() else { return };
        let events = self.events_between(l.day, l.day);
        if events.is_empty() {
            return;
        }
        // what's open on top of it closes first
        let covered = egui::Popup::is_any_open(ctx) || self.popup.is_some() || self.quick.is_some() || self.editor.is_some() || self.modal.is_some() || self.scope.is_some();
        let pal = self.pal;
        let (w, margin) = (250.0, 12.0);
        let screen = ctx.content_rect();
        let h = 84.0 + 24.0 * events.len() as f32;
        let x = (l.anchor.center().x - w / 2.0 - margin).clamp(10.0, (screen.right() - w - 34.0).max(10.0));
        let y = (l.anchor.top() - 8.0).clamp(10.0, (screen.bottom() - h - 24.0).max(10.0));
        let mut keep = true;
        let shown = egui::Window::new("day_list")
            .id(Id::unique("day_list"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos2(x, y))
            .min_height(screen.height() - 20.0) // (how high it may be)
            .constrain(true)
            .frame(egui::Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(egui::CornerRadius::same(16)).inner_margin(egui::Margin::same(margin as i8)))
            .show(ctx, |ui| {
                ui.set_width(w);
                let (head, _) = ui.allocate_exact_size(vec2(w, 58.0), Sense::hover());
                let p = ui.painter().clone();
                let today = l.day == self.today;
                p.text(pos2(head.center().x, head.top() + 7.0), Align2::CENTER_CENTER, weekday_short(l.day), bold(11.0), if today { pal.accent } else { pal.dim });
                let at = Rect::from_center_size(pos2(head.center().x, head.top() + 34.0), vec2(38.0, 38.0));
                let day = ui.interact(at, Id::unique("day_list_day"), Sense::click());
                if today || day.hovered() {
                    p.circle_filled(at.center(), 19.0, if today { pal.accent } else { pal.hover });
                }
                p.text(at.center(), Align2::CENTER_CENTER, l.day.day().to_string(), font(21.0), if today { pal.on_accent } else { pal.text });
                if day.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Open this day").clicked() {
                    self.actions.push(Action::GoDay(l.day));
                }
                let close = Rect::from_min_size(pos2(head.right() - 30.0, head.top() - 4.0), vec2(34.0, 34.0));
                keep &= !crate::app::icon_button(&mut ui.new_child(egui::UiBuilder::new().max_rect(close)), icon::CLOSE, "Close").clicked();

                egui::ScrollArea::vertical().max_height((screen.height() - 130.0).max(100.0)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for e in &events {
                        let sense = if self.movable(e) { Sense::click_and_drag() } else { Sense::click() };
                        let (r, _) = ui.allocate_exact_size(vec2(w, 21.0), Sense::hover());
                        let resp = ui.interact(r, Id::unique(("day_list", &e.cal_id, &e.id)), sense);
                        let p = ui.painter().clone();
                        let mark = if e.is_long() { self.draw_chip(&p, r, e, e.start_date() >= l.day, e.last_date() <= l.day) } else { self.draw_line(&p, r, e, resp.hovered(), false) };
                        self.drag_by_days(ui, &resp, e, |_| l.day); // (to another day in the month)
                        keep &= self.day_drag.is_none();
                        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                        let before = if e.is_long() { 12.0 } else { 66.0 };
                        let resp = self.full_text(resp, &p, e, &[(e.title_or_default(), bold(12.0), r.width() - before)]);
                        self.event_clicks(&resp, e, r.expand2(vec2(margin, 0.0)));
                        self.tick(ui, e, mark, "day_list");
                    }
                });
            });
        if let Some(r) = &shown {
            crate::anim::pop(ctx, "day_list", r.response.layer_id, r.response.rect, 6.0);
            keep &= covered || l.opened == self.frame_nr || !r.response.clicked_elsewhere();
        }
        if keep {
            self.day_list = Some(l);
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

    /// The date at the start of a day's lines. A click opens that day.
    fn agenda_day(&mut self, ui: &egui::Ui, r: Rect, d: NaiveDate, salt: &str) {
        let (pal, today, p) = (self.pal, d == self.today, ui.painter());
        let format = match (d.year() == self.today.year(), r.width() < NARROW) {
            (true, _) => "%b, %a",
            (_, true) => "%b %Y",
            _ => "%b %Y, %a",
        };
        let c = pos2(r.left() + 36.0, r.center().y);
        let g = p.layout_no_wrap(d.format(format).to_string().to_uppercase(), bold(11.0), if today { pal.accent } else { pal.dim });
        let x = r.left() + 62.0;
        let resp = ui.interact(Rect::from_min_max(pos2(c.x - 18.0, r.top()), pos2(x + g.size().x, r.bottom())), Id::unique(("agenda_day", salt, d)), Sense::click());
        if today || resp.hovered() {
            p.circle_filled(c, 17.0, if today { pal.accent } else { pal.hover });
        }
        p.text(c, Align2::CENTER_CENTER, d.day().to_string(), font(21.0), if today { pal.on_accent } else { pal.text });
        p.galley(pos2(x, c.y - g.size().y / 2.0), g, pal.dim);
        if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Open this day").clicked() {
            self.actions.push(Action::GoDay(d));
        }
    }

    /// One event on day `d`, in the schedule or the search results (`part`: where).
    fn agenda_row(&mut self, ui: &mut egui::Ui, e: &Event, d: NaiveDate, first_of_day: bool, part: &str) {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
        if !ui.is_rect_visible(r) {
            return;
        }
        let (pal, h24) = (self.pal, self.settings.use_24h);
        let p = ui.painter().clone();
        let narrow = r.width() < NARROW;
        let c = pos2(r.left() + if narrow { 136.0 } else { 166.0 }, r.center().y);
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        if resp.hovered() {
            p.rect_filled(r.with_min_x(c.x - 16.0), 8, pal.hover);
        }
        if first_of_day {
            self.agenda_day(ui, r, d, part);
        }
        let past = e.end < right_now() || e.event_type == DONE;
        let color = if past { theme::mix(self.ev_color(e), pal.bg, 0.4) } else { self.ev_color(e) };
        let mark = mark_of(e).map(|m| {
            p.text(c, Align2::CENTER_CENTER, m, font(15.0), color);
            Rect::from_center_size(c, vec2(22.0, 22.0))
        });
        if mark.is_none() {
            p.circle_filled(c, 6.0, color);
        }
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
        let tc = if past { pal.dim } else { pal.text };
        p.text(pos2(c.x + 20.0, c.y), Align2::LEFT_CENTER, when, font(13.0), tc);

        // the title, and the place after it
        let mut x = c.x + if narrow { 124.0 } else { 170.0 };
        let mut write = |text: &str, fmt: TextFormat, share: f32| {
            let room = (r.right() - 12.0 - x) * share;
            if room > 30.0 {
                let color = fmt.color;
                let g = p.layout_job(bidi::job(&p, text, fmt, room, 1));
                let w = g.size().x;
                p.galley(pos2(bidi::left_x(&g, x), c.y - g.size().y / 2.0), g, color);
                x += w + 14.0;
            }
        };
        write(&e.title_or_default(), title_fmt(e, bold(13.5), tc), if e.location.is_empty() { 1.0 } else { 0.65 });
        write(&e.location, TextFormat::simple(font(12.5), pal.dim), 1.0);

        if (resp.clicked() || resp.secondary_clicked()) && self.find_event(&e.key()).is_none() {
            self.insert_local(e.clone()); // (found in a month that isn't here)
        }
        self.event_clicks(&resp, e, r);
        self.tick(ui, e, mark, (part, d));
    }

    pub fn schedule_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let (from, to) = self.visible_range();
        let now = right_now();
        let events = self.events_between(from, to);
        let mut days: BTreeMap<NaiveDate, Vec<&Event>> = BTreeMap::new();
        for e in &events {
            let (mut d, last) = (e.start_date().max(from), e.last_date().min(to));
            while d <= last {
                days.entry(d).or_default().push(e);
                d += Duration::days(1);
            }
        }
        if (from..=to).contains(&self.today) {
            days.entry(self.today).or_default();
        }
        let mut sa = egui::ScrollArea::vertical().id_salt(("schedule", from)).auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_now) {
            sa = sa.vertical_scroll_offset(0.0);
        }
        sa.show(ui, |ui| {
            ui.add_space(8.0);
            for (d, list) in &days {
                if list.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                    self.agenda_day(ui, r, *d, "schedule");
                    ui.painter().text(pos2(r.left() + if r.width() < NARROW { 130.0 } else { 160.0 }, r.center().y), Align2::LEFT_CENTER, "Nothing planned today", font(13.0), pal.dim);
                }
                // (the time it is now, between what was and what's next)
                let mut line = *d == self.today && list.iter().any(|e| !e.is_long());
                for (j, e) in list.iter().enumerate() {
                    if line && !e.is_long() && e.start > now {
                        now_line(ui, pal);
                        line = false;
                    }
                    self.agenda_row(ui, e, *d, j == 0, "schedule");
                }
                if line {
                    now_line(ui, pal);
                }
                separator(ui, pal);
            }
            ui.add_space(if events.is_empty() { 60.0 } else { 10.0 });
            ui.vertical_centered(|ui| {
                if events.is_empty() {
                    ui.label(egui::RichText::new(format!("Nothing planned until {}", month_day(to))).size(16.0).color(pal.dim));
                } else {
                    ui.label(egui::RichText::new(format!("Until {}", month_day(to))).size(12.0).color(pal.dim));
                }
                ui.add_space(4.0);
                if ui.button("Show later events").clicked() {
                    self.agenda_days += AGENDA_DAYS;
                }
            });
            ui.add_space(24.0);
        });
    }

    /// What was found, as it is now: without what has been deleted since.
    fn found(&self) -> Vec<Event> {
        let here: HashMap<(&str, &str), &Event> = self.buckets.values().flatten().map(|e| ((e.cal_id.as_str(), e.id.as_str()), e)).collect();
        let gone = |e: &Event| self.demo || months_between(e.start_date(), e.last_date()).iter().any(|m| self.fetched.contains(&(e.cal_id.clone(), *m)));
        let now = |e: &Event| match here.get(&(e.cal_id.as_str(), e.id.as_str())) {
            Some(e) => Some((*e).clone()),
            None => Some(e).filter(|e| !gone(e)).cloned(),
        };
        let mut v: Vec<Event> = self.search.results.iter().flatten().filter_map(now).collect();
        v.sort_by_key(|e| e.start);
        v
    }

    pub fn search_view(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let now = right_now();
        let (mut past, next): (Vec<Event>, Vec<Event>) = self.found().into_iter().partition(|e| e.end < now);
        past.reverse(); // (what was just now first)
        let undated = self.undated_matches(&self.search.last_query);
        let n = past.len() + next.len() + undated.len();
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::app::icon_button(ui, icon::CLOSE, "Close search (Esc)").clicked() {
                    self.close_search();
                }
                if self.search.running {
                    ui.add(egui::Spinner::new().size(16.0));
                }
                let q = bidi::isolate(&self.search.last_query);
                let label = if self.search.running { format!("Searching for “{q}”…") } else { format!("{n} result{} for “{q}”", if n == 1 { "" } else { "s" }) };
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                let g = bidi::galley(ui.painter(), &label, font(17.0), pal.text, r.width(), 1);
                ui.painter().galley(pos2(bidi::left_x(&g, r.left()), r.center().y - g.size().y / 2.0), g, pal.text);
            });
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt(("search", &self.search.last_query)).auto_shrink([false, false]).show(ui, |ui| {
            let head = |ui: &mut egui::Ui, title: &str| {
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    ui.label(egui::RichText::new(title).font(bold(13.0)).color(pal.dim));
                });
            };
            if !self.search.missing.is_empty() {
                head(ui, &format!("Couldn't search in {}", self.search.missing.join(", ")));
            }
            for (title, list) in [("Upcoming", &next), ("Past", &past)] {
                let mut last: Option<NaiveDate> = None;
                for e in list {
                    let d = e.start_date();
                    match last {
                        None => head(ui, title),
                        Some(l) if l != d => separator(ui, pal),
                        _ => {}
                    }
                    self.agenda_row(ui, e, d, last != Some(d), title);
                    last = Some(d);
                }
                if last.is_some() {
                    ui.add_space(10.0);
                }
            }
            if !undated.is_empty() {
                head(ui, "Tasks without a date");
                for t in &undated {
                    ui.horizontal(|ui| {
                        ui.add_space(30.0);
                        ui.vertical(|ui| self.open_task_row(ui, t));
                    });
                }
            }
            if n == 0 && !self.search.running {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("No matching events").size(16.0).color(pal.dim));
                });
            }
        });
    }
}

/// The line under a day's events.
fn separator(ui: &mut egui::Ui, pal: Pal) {
    let y = ui.cursor().top() + 2.0;
    ui.painter().hline(ui.max_rect().left()..=ui.max_rect().right(), y, Stroke::new(1.0, pal.line));
    ui.add_space(5.0);
}

/// The time it is now, between two lines of the schedule.
fn now_line(ui: &egui::Ui, pal: Pal) {
    let r = ui.max_rect();
    let x = r.left() + if r.width() < NARROW { 136.0 } else { 166.0 };
    let y = ui.cursor().top() - ui.spacing().item_spacing.y / 2.0;
    ui.painter().hline(x..=r.right() - 8.0, y, Stroke::new(1.5, pal.now));
    ui.painter().circle_filled(pos2(x, y), 4.0, pal.now);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(n: i64) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 20).unwrap() + Duration::days(n)
    }

    /// From one hour to another: which column, of how many, and how many it fills.
    fn columns(times: &[(i64, i64)]) -> Vec<(usize, usize, usize)> {
        let mut segs: Vec<Seg> = times.iter().enumerate().map(|(k, (s, e))| Seg { ev: k, day: 0, s: s * 60, e: e * 60, col: 0, ncols: 0, span: 0 }).collect();
        layout_columns(&mut segs, 20);
        segs.sort_by_key(|s| s.ev);
        segs.iter().map(|s| (s.col, s.ncols, s.span)).collect()
    }

    #[test]
    fn events_at_the_same_time() {
        assert_eq!(columns(&[(9, 10)]), [(0, 1, 1)]);
        // one after the other: both as wide as the day
        assert_eq!(columns(&[(9, 10), (10, 11)]), [(0, 1, 1), (0, 1, 1)]);
        // a long one next to two short ones
        assert_eq!(columns(&[(9, 12), (9, 10), (10, 12)]), [(0, 2, 1), (1, 2, 1), (1, 2, 1)]);
        // three at nine, and one later that's only next to the first: it fills the rest
        assert_eq!(columns(&[(9, 13), (9, 10), (9, 10), (11, 12)]), [(0, 3, 1), (1, 3, 1), (2, 3, 1), (1, 3, 2)]);
        // what comes after all of them starts over
        assert_eq!(columns(&[(9, 11), (10, 12), (12, 13)]), [(0, 2, 1), (1, 2, 1), (0, 1, 1)]);
        // no two of them ever cover each other
        for seed in 0..300i64 {
            let mut x = seed * 7919 + 13;
            let mut next = |n: i64| {
                x = (x * 1103515245 + 12345) % 2147483648;
                x / 65536 % n
            };
            let times: Vec<(i64, i64)> = (0..2 + next(9)).map(|_| (next(20), 1 + next(4))).map(|(s, l)| (s, s + l)).collect();
            let at = columns(&times);
            for i in 0..at.len() {
                assert!(at[i].2 > 0 && at[i].0 + at[i].2 <= at[i].1, "{times:?} {at:?}");
                for j in 0..i {
                    let together = times[i].0 < times[j].1 && times[j].0 < times[i].1;
                    let beside = at[i].0 + at[i].2 <= at[j].0 || at[j].0 + at[j].2 <= at[i].0;
                    assert!(!together || beside, "{times:?} {at:?}");
                }
            }
        }
    }

    #[test]
    fn events_that_last_days() {
        let days: Vec<NaiveDate> = (0..7).map(day).collect();
        let long = |from: i64, len: i64| Event { all_day: true, start: local_midnight(day(from)), end: local_midnight(day(from + len)), ..Default::default() };
        // the first goes on from last week; the third fits beside it
        let events = [long(-3, 5), long(1, 3), long(4, 9), long(2, 1)];
        assert_eq!(strip_rows(&events, &days), [(0, 0, 0, 1), (1, 1, 1, 3), (2, 0, 4, 6), (3, 0, 2, 2)]);
    }

    #[test]
    fn past_midnight_and_when_the_clocks_change() {
        let at = |d: NaiveDate, m: i64| local_at(d, m);
        let party = Event { start: at(day(0), 22 * 60), end: at(day(1), 90), ..Default::default() };
        assert_eq!(day_piece(&party, day(0)), Some((22 * 60, 1440)));
        assert_eq!(day_piece(&party, day(1)), Some((0, 90)));
        assert_eq!((day_piece(&party, day(-1)), day_piece(&party, day(2))), (None, None));
        let till = Event { start: at(day(0), 22 * 60), end: at(day(1), 0), ..Default::default() };
        assert_eq!(day_piece(&till, day(1)), None);
        // every day of a year: ten o'clock is ten o'clock, on days with 23 or 25 hours too
        for n in 0..370 {
            let e = Event { start: at(day(n), 600), end: at(day(n), 660), ..Default::default() };
            assert_eq!(day_piece(&e, day(n)), Some((600, 660)), "{}", day(n));
        }
    }

    #[test]
    fn where_things_are_dropped() {
        // hardly moved up or down: the time stays; else a quarter of an hour
        assert_eq!([601, 605, 612, 613, 640].map(|m| moved_to(m, 605)), [605, 605, 605, 615, 645]);
        assert_eq!([3600 - 5, 3605].map(|m| moved_to(m, 0)), [3600, 3600], "a day later");
        assert_eq!([600, 604, 606, 611, 613].map(|m| closest(m, 605)), [600, 605, 605, 615, 615]);
        // dragged out, down and up
        assert_eq!((dragged_out(541, 655), dragged_out(655, 541)), ((540, 660), (540, 660)));
        assert_eq!((dragged_out(538, 660), dragged_out(662, 538)), ((540, 660), (540, 660)));
        assert_eq!((dragged_out(541, 543), dragged_out(1439, 1439)), ((540, 555), (1425, 1440)));
    }
}
