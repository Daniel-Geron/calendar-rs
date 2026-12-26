//! The days in the "Plan my days" window: an hour grid with your events (muted) and the planned
//! sessions, which can be dragged, stretched and clicked. Clicking a free time adds to it.

use crate::anim;
use crate::bidi;
use crate::model::*;
use crate::planner::{self, Activity, DayPlan, STEP, Session, Why, fmt_h};
use crate::planui::{Busy, Do, Look, PlanUi, day_over, length_edit, menu_row, midnight, now};
use crate::theme::{self, bold, font, icon};
use crate::views::{Seg, baseline, block_size, draw_text, draw_text_centered, floor_to, layout_columns};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};
use egui::{
    self, Align2, Button, Color32, CursorIcon, Id, Key, Modifiers, Painter, PointerButton, Popup, PopupCloseBehavior, Pos2, Rect, RectAlign, Response, RichText, ScrollArea,
    Sense, SetOpenCommand, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2,
};

/// Width of the hours on the left.
const GUTTER: f32 = 52.0;
/// The least a session can be stretched to (minutes).
const SHORTEST: i64 = 15;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Grip {
    Move,
    Top,
    Bottom,
}

/// A session that is being moved or stretched.
pub struct Drag {
    /// Its place in the plan.
    pub index: usize,
    grip: Grip,
    /// Minutes between its start and where it was grabbed.
    grab: i64,
    /// The plan as it will be, and the session's place in there.
    pub to: Vec<Session>,
    pub at: usize,
    /// What there is no more room for.
    pub lost: Vec<String>,
}

/// A free time that was clicked, or dragged over.
pub struct Slot {
    day: NaiveDate,
    /// From when to when (minutes since the day's midnight).
    a: i64,
    b: i64,
    /// Dragged over: exactly this long.
    exact: bool,
    /// The mouse button is still down.
    dragging: bool,
}

/// How many days fit next to each other.
pub fn columns(width: f32) -> usize {
    (((width - GUTTER) / 94.0) as usize).clamp(1, 7)
}

/// When a session on `d` can start at the earliest (minutes since its midnight).
fn earliest(p: &PlanUi, d: &DayPlan) -> i64 {
    let t = now();
    let passed = (t - midnight(d.day)).num_minutes() + (t.second() > 0) as i64;
    ((d.start - midnight(d.day)).num_minutes()).max((passed + p.cfg.grid() - 1).div_euclid(p.cfg.grid()) * p.cfg.grid())
}

/// The free time around minute `m` of a day.
fn gap(p: &PlanUi, d: &DayPlan, m: i64) -> Option<(i64, i64)> {
    let m0 = midnight(d.day);
    let (mut a, mut b) = (earliest(p, d), (d.end - m0).num_minutes());
    let taken = p.plan.sessions.iter().map(|s| (s.start, s.end)).chain(p.busy.iter().filter(|b| b.blocks).map(|b| (b.start, b.end)));
    for (s, e) in taken {
        let (s, e) = ((s - m0).num_minutes(), (e - m0).num_minutes());
        if s <= m && m < e {
            return None;
        }
        if e <= m {
            a = a.max(e);
        } else {
            b = b.min(s);
        }
    }
    (m >= a && b - a >= STEP).then_some((a, b))
}

/// Where a click at minute `m` would add something: up to one session length of free time.
fn slot_at(p: &PlanUi, d: &DayPlan, m: i64) -> Option<(i64, i64)> {
    let (a, b) = gap(p, d, m)?;
    let grid = p.cfg.grid();
    let mut s = floor_to(m, grid).max(a);
    if b - s < SHORTEST {
        s = (b - SHORTEST).max(a);
    }
    Some((s, (s + p.cfg.block as i64).min(b)))
}

/// Puts the dragged session where the mouse is.
fn drag_to(p: &PlanUi, d: &mut Drag, day: &DayPlan, m: i64) {
    let from = &p.plan.sessions[d.index];
    let m0 = midnight(day.day);
    let grid = p.cfg.grid();
    let round = |m: i64| floor_to(m + grid / 2, grid);
    let (lo, hi) = (earliest(p, day), (day.end - m0).num_minutes());
    let len = from.minutes();
    let mine = midnight(p.day_of(from.start).unwrap_or(from.start.date()));
    let (s, e) = ((from.start - mine).num_minutes(), (from.end - mine).num_minutes());
    let least = SHORTEST.min(len);
    let (m0, s, e) = match d.grip {
        Grip::Move => {
            if hi - lo < len {
                return; // no room on that day
            }
            let s = round(m - d.grab).clamp(lo, hi - len);
            (m0, s, s + len)
        }
        // (stretching stays on its own day)
        Grip::Top => (mine, round(m).max(lo.min(s)).min(e - least), e),
        Grip::Bottom => (mine, s, round(m).max(s + least).min(hi.max(e))),
    };
    let (start, end) = (m0 + Duration::minutes(s), m0 + Duration::minutes(e));
    let now = &d.to[d.at];
    if now.start == start && now.end == end {
        return;
    }
    let mut v = p.plan.sessions.clone();
    let act = v[d.index].act;
    if (v[d.index].start, v[d.index].end) == (start, end) {
        (d.to, d.at, d.lost) = (v, d.index, vec![]);
        return;
    }
    (v[d.index].start, v[d.index].end, v[d.index].keep) = (start, end, true);
    d.lost = p.with_input(|i| planner::make_way(i, &p.plan.days, &mut v, d.index));
    d.at = v.iter().position(|x| x.act == act && x.start == start && x.end == end).unwrap_or(0);
    d.to = v;
}

pub fn show(ui: &mut Ui, p: &mut PlanUi, l: &Look, days: &[DayPlan], todo: &mut Vec<Do>) {
    if days.is_empty() {
        let r = ui.available_rect_before_wrap();
        message(ui, r, l, "None of these days are planned", "Choose more weekdays on the left, or more days.", None);
        return;
    }
    anim::page(ui, "plan", 0, days[0].day.num_days_from_ce() as i64, |ui| grid(ui, p, l, days, todo));
}

/// What's on screen of a session.
struct Block {
    i: usize,
    r: Rect,
    /// Where it can be pinned.
    pin: Option<Rect>,
    /// Its name doesn't fit in it.
    cut: bool,
}

fn grid(ui: &mut Ui, p: &mut PlanUi, l: &Look, days: &[DayPlan], todo: &mut Vec<Do>) {
    let pal = l.pal;
    let ctx = ui.ctx().clone();
    let full = ui.available_rect_before_wrap();
    let n = days.len();
    let col_w = (full.width() - GUTTER) / n as f32;
    let x = |i: usize| full.left() + GUTTER + i as f32 * col_w;
    let t = now();

    // ---- the days' names, and what lasts all day
    let many = p.plan.days.iter().filter(|d| !d.off).count() > 1;
    let mut top = full.top();
    if many {
        let calm = p.drag.is_none() && !Popup::is_any_open(&ctx);
        for (i, d) in days.iter().enumerate() {
            let c = if d.day == l.today { pal.accent } else { pal.text };
            let left = x(i) + 8.0;
            ui.painter().text(pos2(left, top + 11.0), Align2::LEFT_CENTER, d.day.format("%a %-d").to_string(), bold(14.0), c);
            let m: i64 = p.plan.sessions.iter().filter(|s| p.day_of(s.start) == Some(d.day)).map(|s| s.minutes()).sum();
            ui.painter().text(pos2(left, top + 29.0), Align2::LEFT_CENTER, if m > 0 { fmt_h(m) } else { "nothing yet".into() }, font(12.0), pal.dim);
            // (only for the day the mouse is over, or it's a lot of buttons)
            if !calm || !ui.rect_contains_pointer(Rect::from_min_max(pos2(x(i), full.top()), pos2(x(i + 1), full.bottom()))) {
                continue;
            }
            let b = Rect::from_center_size(pos2(x(i + 1) - 20.0, top + 19.0), vec2(28.0, 28.0));
            let r = ui.interact(b, Id::unique(("plan_roll", d.day)), Sense::click());
            if r.hovered() {
                ui.painter().circle_filled(b.center(), 14.0, pal.hover);
            }
            theme::icon_in(ui.painter(), b.center(), icon::REFRESH, 12.0, if r.hovered() { pal.text } else { pal.dim });
            if r.on_hover_text("Shuffle only this day").on_hover_cursor(CursorIcon::PointingHand).clicked() {
                todo.push(Do::ShuffleDay(d.day));
            }
        }
        top += 42.0;
    }
    let chips: Vec<Vec<&Busy>> = days.iter().map(|d| p.busy.iter().filter(|b| b.all_day && b.start < midnight(d.day) + Duration::days(1) && b.end > midnight(d.day)).collect()).collect();
    let rows = chips.iter().map(|c| c.len()).max().unwrap_or(0).min(2);
    for (i, v) in chips.iter().enumerate() {
        for (k, b) in v.iter().take(rows).enumerate() {
            let r = Rect::from_min_size(pos2(x(i) + 3.0, top + k as f32 * 22.0), vec2(col_w - 9.0, 19.0));
            let more = v.len().saturating_sub(rows);
            let last = k + 1 == rows && more > 0;
            let clip = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
            clip.rect_filled(r, 5, muted(l, b.color));
            let mut inner = r.shrink2(vec2(7.0, 0.0));
            if last {
                let w = clip.text(inner.right_center(), Align2::RIGHT_CENTER, format!("+{more}"), bold(11.0), pal.dim).width();
                inner.max.x -= w + 6.0;
            }
            draw_text_centered(&clip, &b.title, font(11.5), theme::mix(pal.text, pal.bg, 0.15), inner);
            if col_w < 200.0 || last {
                let all: Vec<&str> = v.iter().map(|b| b.title.as_str()).collect();
                tip(ui.interact(r, Id::unique(("plan_all_day", i, k)), Sense::hover()), l, &all.iter().map(|t| (*t, false)).collect::<Vec<_>>());
            }
        }
    }
    top += rows as f32 * 22.0 + if rows > 0 { 4.0 } else { 0.0 };

    // ---- the hours: as high as fits, but never too small to use
    let (mut a, mut b) = (p.cfg.day_start as i64, p.cfg.end_min());
    for s in &p.plan.sessions {
        if let Some(d) = p.day_of(s.start).filter(|d| days.iter().any(|x| x.day == *d)) {
            a = a.min((s.start - midnight(d)).num_minutes());
            b = b.max((s.end - midnight(d)).num_minutes());
        }
    }
    let (a, b) = (floor_to(a, 60), floor_to(b + 59, 60));
    let area = Rect::from_min_max(pos2(full.left(), top), full.max);
    let hours = (b - a) as f32 / 60.0;
    const PAD: f32 = 7.0;
    let hour_h = ((area.height() - 2.0 * PAD) / hours).clamp(44.0, 100.0);
    let height = hours * hour_h + 2.0 * PAD;
    // (a bit wider than the days, so that the scroll bar isn't on top of them)
    let view = Rect::from_min_max(area.min, pos2(area.right() + 8.0, area.bottom()));
    let mut ui = ui.new_child(UiBuilder::new().id_salt("plan_hours").max_rect(view));
    let mut sa = ScrollArea::vertical().id_salt("plan_grid").auto_shrink([false, false]);
    if std::mem::take(&mut p.scroll) {
        // to the first thing that's still ahead (or to now, if there's nothing)
        let ahead = days.iter().flat_map(|d| p.plan.sessions.iter().filter(|s| p.day_of(s.start) == Some(d.day)).map(|s| (s.start - midnight(d.day)).num_minutes()));
        let first = ahead.min().unwrap_or((t - midnight(days[0].day)).num_minutes()).max(a);
        let y = (first - a) as f32 / 60.0 * hour_h - 20.0;
        sa = sa.vertical_scroll_offset(y.clamp(0.0, (height - area.height()).max(0.0)));
    }
    sa.show(&mut ui, |ui| {
        let (all, resp) = ui.allocate_exact_size(vec2(area.width(), height), Sense::click_and_drag());
        let y0 = all.top() + PAD;
        let y = |m: i64| y0 + (m - a) as f32 / 60.0 * hour_h;
        let minute = |py: f32| a + ((py - y0) / hour_h * 60.0).floor() as i64;
        let col = |px: f32| (((px - x(0)) / col_w).floor().max(0.0) as usize).min(n - 1);
        let clip = ui.painter().clone();

        // ---- what's behind it all
        for (i, d) in days.iter().enumerate() {
            let m0 = midnight(d.day);
            let from = ((d.start - m0).num_minutes()).max((t - m0).num_minutes()).clamp(a, b);
            let shade = |s: i64, e: i64| {
                if s < e {
                    clip.rect_filled(Rect::from_min_max(pos2(x(i), y(s)), pos2(x(i + 1), y(e))), 0, theme::mix(pal.bg, pal.hover, 0.55));
                }
            };
            shade(a, from);
            shade((d.end - m0).num_minutes().max(from), b);
        }
        for h in a / 60..=b / 60 {
            clip.hline(x(0) - 6.0..=x(n), y(h * 60), Stroke::new(1.0, theme::mix(pal.line, pal.bg, 0.35)));
            clip.text(pos2(x(0) - 11.0, y(h * 60)), Align2::RIGHT_CENTER, fmt_minutes((h * 60 % 1440) as u32, l.h24), font(11.0), pal.dim);
        }
        for i in 0..n {
            clip.vline(x(i), y(a)..=y(b), Stroke::new(1.0, theme::mix(pal.line, pal.bg, 0.35)));
        }

        // ---- your events
        let mut taken: Vec<Vec<(i64, i64)>> = vec![vec![]; n];
        let mut seen: Vec<(Rect, usize)> = vec![];
        for (i, d) in days.iter().enumerate() {
            let m0 = midnight(d.day);
            let mut segs: Vec<Seg> = vec![];
            for (k, ev) in p.busy.iter().enumerate().filter(|(_, ev)| !ev.all_day) {
                let (s, e) = ((ev.start - m0).num_minutes().max(a), (ev.end - m0).num_minutes().min(b));
                if s < e {
                    segs.push(Seg { ev: k, day: i, s, e, col: 0, ncols: 1, span: 1 });
                }
            }
            layout_columns(&mut segs, 15);
            for g in &segs {
                let w = (col_w - 9.0) / g.ncols as f32;
                let left = x(i) + 3.0 + g.col as f32 * w;
                let r = Rect::from_min_max(pos2(left, y(g.s) + 0.5), pos2(left + w * g.span as f32 - 1.0, y(g.e).max(y(g.s) + 11.0) - 1.0));
                if clip.clip_rect().intersects(r) {
                    draw_busy(&clip, r, &p.busy[g.ev], l);
                    seen.push((r, g.ev));
                }
                taken[i].push((g.s, g.e));
            }
        }

        // ---- now
        for (i, d) in days.iter().enumerate() {
            let m = (t - midnight(d.day)).num_minutes();
            if m > a && m < b && (m < 1440 || i + 1 == n) {
                clip.circle_filled(pos2(x(i), y(m)), 4.0, pal.now);
                clip.hline(x(i)..=x(i + 1) - 2.0, y(m), Stroke::new(1.5, pal.now));
            }
        }

        // ---- the plan
        let popup_open = Popup::is_any_open(&ctx);
        let mouse = resp.hover_pos().filter(|_| p.drag.is_none() && !p.slot.as_ref().is_some_and(|s| s.dragging));
        let fresh = anim::since_change(&ctx, Id::unique("plan_rolls"), p.rolls);
        let mut blocks: Vec<Block> = vec![];
        let list = p.drag.as_ref().map_or(&p.plan.sessions, |d| &d.to);
        let held = p.drag.as_ref().map(|d| d.at);
        let mut order: Vec<usize> = (0..list.len()).filter(|i| Some(*i) != held).collect();
        order.extend(held); // on top
        for k in order {
            let s = &list[k];
            let Some(i) = p.day_of(s.start).and_then(|d| days.iter().position(|x| x.day == d)) else { continue };
            let m0 = midnight(days[i].day);
            let (from, to) = ((s.start - m0).num_minutes(), (s.end - m0).num_minutes());
            let mut r = Rect::from_min_max(pos2(x(i) + 3.0, y(from) + 0.5), pos2(x(i + 1) - 6.0, y(to) - 1.0));
            if held != Some(k) && taken[i].iter().any(|(a, b)| *a < to && *b > from) {
                r.min.x += r.width() * 0.3; // (what's under it stays readable)
            }
            if !clip.clip_rect().intersects(r) {
                continue;
            }
            let hot = held.is_none() && !popup_open && mouse.is_some_and(|q| r.contains(q));
            let open = p.menu == Some(s.start);
            let mut q = clip.clone();
            if fresh < 1.0 {
                r = r.translate(vec2(0.0, 6.0 * (1.0 - fresh)));
                q.multiply_opacity(0.15 + 0.85 * fresh);
            }
            if held == Some(k) {
                q.add(egui::epaint::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(90) }.as_shape(r, 7));
            }
            let (pin, cut) = draw_session(&q, r, s, l, hot || open || held == Some(k));
            blocks.push(Block { i: k, r, pin, cut });
        }

        // ---- the mouse
        let hit = |q: Pos2| blocks.iter().rev().find(|b| b.r.contains(q));
        let grip = |r: Rect, py: f32| {
            let zone = (r.height() * 0.3).min(8.0);
            if py > r.bottom() - zone {
                Grip::Bottom
            } else if py < r.top() + zone && r.height() >= 28.0 {
                Grip::Top // (a very short one keeps its upper part for moving it)
            } else {
                Grip::Move
            }
        };
        let mut open_menu = false;
        let mut open_slot = false;
        if let Some(q) = mouse.filter(|_| !popup_open) {
            match hit(q) {
                Some(b) => {
                    let on_pin = b.pin.is_some_and(|r| r.contains(q));
                    let g = grip(b.r, q.y);
                    ctx.set_cursor_icon(if g != Grip::Move && !on_pin { CursorIcon::ResizeVertical } else { CursorIcon::PointingHand });
                    if on_pin {
                        let kept = list[b.i].keep;
                        resp.clone().on_hover_text_at_pointer(if kept { "Stays here when you shuffle. Click to let go of it" } else { "Keep it here when shuffling" });
                    } else if b.cut {
                        let s = &list[b.i];
                        tip(resp.clone(), l, &[(&s.title, false), (&range(s.start, s.end, l.h24), true)]);
                    }
                }
                None => {
                    if let Some((r, k)) = seen.iter().rev().find(|(r, _)| r.contains(q)) {
                        let ev = &p.busy[*k];
                        if r.height() < 34.0 || r.width() < 110.0 {
                            tip(resp.clone(), l, &[(&ev.title, false), (&range(ev.start, ev.end, l.h24), true)]);
                        }
                    }
                    // a click here adds something
                    let i = col(q.x);
                    if let Some((s, e)) = slot_at(p, &days[i], minute(q.y)).filter(|_| q.x >= x(0) && p.cfg.acts.iter().any(|a| a.ready())) {
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                        let r = Rect::from_min_max(pos2(x(i) + 3.0, y(s) + 0.5), pos2(x(i + 1) - 6.0, y(e) - 1.0));
                        clip.rect(r, 6, theme::mix(pal.bg, pal.accent, 0.07), Stroke::new(1.0, theme::mix(pal.bg, pal.accent, 0.35)), StrokeKind::Inside);
                        clip.text(r.min + vec2(9.0, (r.height() / 2.0).min(12.0)), Align2::LEFT_CENTER, format!("+  {}", fmt_minutes((s % 1440) as u32, l.h24)), font(12.0), pal.dim);
                    }
                }
            }
        }
        let origin = ctx.input(|i| i.pointer.press_origin());
        if resp.drag_started_by(PointerButton::Primary) && p.drag.is_none() {
            if let Some(q) = origin {
                (p.menu, p.slot) = (None, None);
                match hit(q) {
                    Some(b) => {
                        let s = &p.plan.sessions[b.i];
                        let start = (s.start - midnight(p.day_of(s.start).unwrap_or(s.start.date()))).num_minutes();
                        p.drag = Some(Drag { index: b.i, grip: grip(b.r, q.y), grab: minute(q.y) - start, to: p.plan.sessions.clone(), at: b.i, lost: vec![] });
                    }
                    None => {
                        let d = &days[col(q.x)];
                        if let Some((s, _)) = gap(p, d, minute(q.y)).filter(|_| q.x >= x(0) && p.cfg.acts.iter().any(|a| a.ready())) {
                            let a = floor_to(minute(q.y), p.cfg.grid()).max(s);
                            p.slot = Some(Slot { day: d.day, a, b: a, exact: true, dragging: true });
                        }
                    }
                }
            }
        }
        let (at, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
        if let Some(mut d) = p.drag.take() {
            if let Some(q) = at.filter(|_| down) {
                drag_to(p, &mut d, &days[col(q.x)], minute(q.y));
            }
            ctx.set_cursor_icon(if d.grip == Grip::Move { CursorIcon::Grabbing } else { CursorIcon::ResizeVertical });
            if !d.lost.is_empty() {
                let g = bidi::galley(&clip, &format!("No room left for {}", d.lost.join(", ")), bold(12.5), l.warn(), area.width() - 60.0, 1);
                let r = Rect::from_center_size(pos2(area.center().x, area.top() + 20.0), g.size() + vec2(24.0, 12.0));
                clip.rect(r, 14, pal.bg, Stroke::new(1.0, l.warn()), StrokeKind::Inside);
                clip.galley(pos2(bidi::left_x(&g, r.left() + 12.0), r.top() + 6.0), g, l.warn());
            }
            p.drag = Some(d);
            if !down {
                todo.push(Do::Drop);
            }
        }
        if let Some(s) = p.slot.as_mut().filter(|s| s.dragging) {
            let d = days.iter().find(|d| d.day == s.day).unwrap_or(&days[0]);
            let (day_end, grid) = ((d.end - midnight(d.day)).num_minutes(), p.cfg.grid());
            if let Some(q) = at {
                s.b = (floor_to(minute(q.y) + grid / 2, grid)).clamp(s.a + SHORTEST, day_end.max(s.a + SHORTEST));
            }
            if !down {
                s.dragging = false;
                p.spot = at.map_or(p.spot, |q| q - all.min);
                open_slot = true;
            }
        }
        // near the edge: scroll along
        if let Some(q) = at.filter(|_| p.drag.is_some() || p.slot.as_ref().is_some_and(|s| s.dragging)) {
            let over = (area.top() + 28.0 - q.y).max(0.0) - (q.y - area.bottom() + 28.0).max(0.0);
            if over != 0.0 && height > area.height() {
                ui.scroll_with_delta_animation(vec2(0.0, over.clamp(-40.0, 40.0) * 0.35), egui::style::ScrollAnimation::none());
                ctx.request_repaint();
            }
        }
        if (resp.clicked() || resp.secondary_clicked()) && p.drag.is_none() {
            if let Some(q) = resp.interact_pointer_pos() {
                p.spot = q - all.min;
                match hit(q) {
                    Some(b) if b.pin.is_some_and(|r| r.contains(q)) && !popup_open => todo.push(Do::Keep(b.i)),
                    Some(b) => {
                        let start = p.plan.sessions[b.i].start;
                        open_menu = p.menu != Some(start);
                        (p.menu, p.slot) = (Some(start), None);
                    }
                    // (with a menu open, the first click only closes it)
                    None if !popup_open && q.x >= x(0) => {
                        let d = &days[col(q.x)];
                        if let Some((a, b)) = slot_at(p, d, minute(q.y)).filter(|_| p.cfg.acts.iter().any(|a| a.ready())) {
                            p.slot = Some(Slot { day: d.day, a, b, exact: false, dragging: false });
                            open_slot = true;
                        }
                    }
                    None => {}
                }
            }
        }

        // ---- the time that's being added to
        let mut slot_rect = None;
        if let Some((s, i)) = p.slot.as_ref().and_then(|s| Some((s, days.iter().position(|d| d.day == s.day)?))) {
            let r = Rect::from_min_max(pos2(x(i) + 3.0, y(s.a) + 0.5), pos2(x(i + 1) - 6.0, y(s.b) - 1.0));
            clip.rect(r, 6, theme::mix(pal.bg, pal.accent, 0.16), Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            let label = format!("{} – {}", fmt_minutes((s.a % 1440) as u32, l.h24), fmt_minutes((s.b % 1440) as u32, l.h24));
            draw_text(&clip.with_clip_rect(r.intersect(clip.clip_rect())), &label, font(12.0), pal.text, r.shrink2(vec2(8.0, if r.height() < 24.0 { 0.0 } else { 4.0 })), 1);
            slot_rect = Some(r);
        }
        // next to the block, or to the mouse if that's a wide one
        let beside = |r: Rect, spot: Vec2| if r.width() < 260.0 { r } else { Rect::from_center_size(all.min + spot, vec2(20.0, 20.0)) };
        if let Some(r) = slot_rect.filter(|_| !p.slot.as_ref().is_some_and(|s| s.dragging)) {
            add_menu(p, l, &resp, beside(r, p.spot), open_slot, days, todo);
        } else if slot_rect.is_none() {
            p.slot = None;
        }
        if let Some(b) = p.menu.and_then(|t| blocks.iter().find(|b| p.plan.sessions.get(b.i).is_some_and(|s| s.start == t))) {
            session_menu(p, l, &resp, beside(b.r, p.spot), b.i, open_menu, todo);
        } else {
            p.menu = None;
        }
    });

    // ---- nothing in it
    if p.plan.sessions.is_empty() && p.drag.is_none() && p.slot.is_none() {
        let any = |f: fn(&Why) -> bool| p.plan.why.values().any(f);
        let today = p.cfg.days == 1 && p.from == l.today;
        let tomorrow = Some("Plan tomorrow");
        let (title, text, button) = if !p.cfg.acts.iter().any(|a| a.ready()) {
            ("Nothing to plan yet".into(), "Add something you'd like to do, or switch something on.", None)
        } else if today && day_over(&p.cfg, p.from) {
            ("There's not much left of today".into(), "Plan tomorrow instead, or set a later end.", tomorrow)
        } else if any(|w| *w == Why::Removed) {
            ("It's all empty now".into(), "Click a free time to put something there, or press Shuffle.", None)
        } else if any(|w| matches!(w, Why::Full(_) | Why::TimeTaken(_))) {
            ("Nothing fits in".into(), "Try other hours or another day, or make things shorter.", None)
        } else if any(|w| *w == Why::Limit) {
            (format!("The {} for this day are used up", fmt_h(p.cfg.max_day as i64)), "What you planned earlier counts too. Raise \"At most\" to plan more.", None)
        } else if today && any(|w| matches!(w, Why::Over(_))) {
            ("It's too late for these today".into(), "Plan tomorrow instead, or click a free time to put something there.", tomorrow)
        } else {
            ("Nothing comes up this time".into(), "Press Shuffle, or click a free time to put something there.", None)
        };
        if message(&mut ui, area, l, &title, text, button) {
            todo.push(Do::NextDay);
        }
    }
}

/// A card in the middle of `area`. True if its button was clicked.
fn message(ui: &mut Ui, area: Rect, l: &Look, title: &str, text: &str, button: Option<&str>) -> bool {
    let pal = l.pal;
    let w = (area.width() - 40.0).clamp(120.0, 330.0);
    // (its x is the middle of the lines)
    let layout = |t: &str, f: egui::FontId, c: Color32| {
        let mut job = egui::text::LayoutJob::simple(t.into(), f, c, w - 40.0);
        job.halign = egui::Align::Center;
        ui.painter().layout_job(job)
    };
    let (a, b) = (layout(title, bold(15.0), pal.text), layout(text, font(13.0), pal.dim));
    let h = a.size().y + b.size().y + 44.0 + if button.is_some() { 48.0 } else { 0.0 };
    let r = Rect::from_center_size(area.center(), vec2(w, h));
    ui.painter().rect(r, 14, pal.bg, Stroke::new(1.0, pal.line), StrokeKind::Inside);
    let y = r.top() + 19.0 + a.size().y;
    ui.painter().galley(pos2(r.center().x, r.top() + 19.0), a, pal.text);
    ui.painter().galley(pos2(r.center().x, y + 6.0), b, pal.dim);
    let Some(t) = button else { return false };
    let at = Rect::from_center_size(pos2(r.center().x, r.bottom() - 36.0), vec2(150.0, 34.0));
    let b = Button::new(RichText::new(t).size(13.5).color(pal.on_accent)).fill(pal.accent).stroke(Stroke::NONE).corner_radius(17);
    ui.put(at, b).clicked()
}

/// A color for things that aren't part of the plan.
fn muted(l: &Look, c: Color32) -> Color32 {
    theme::mix(l.pal.bg, c, if l.pal.dark { 0.24 } else { 0.17 })
}

/// "09:00 – 10:30"
fn range(a: NaiveDateTime, b: NaiveDateTime, h24: bool) -> String {
    let m = |t: NaiveDateTime| fmt_minutes(t.hour() * 60 + t.minute(), h24);
    format!("{} – {}", m(a), m(b))
}

/// A tooltip that shows text in either direction. (text, dimmed)
fn tip(resp: Response, l: &Look, lines: &[(&str, bool)]) {
    resp.on_hover_ui_at_pointer(|ui| {
        for (t, dim) in lines {
            let g = bidi::galley(ui.painter(), t, if *dim { font(12.0) } else { bold(13.0) }, if *dim { l.pal.dim } else { l.pal.text }, 300.0, 4);
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().galley(pos2(bidi::draw_x(&g, r.left(), r.right()), r.top()), g, l.pal.text);
        }
    });
}

fn draw_busy(p: &Painter, r: Rect, ev: &Busy, l: &Look) {
    let pal = l.pal;
    let color = if ev.done { pal.dim } else { pal.text };
    if ev.blocks {
        p.rect_filled(r, 5, muted(l, ev.color));
        p.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 }, ev.color);
    } else {
        p.rect(r, 5, pal.bg, Stroke::new(1.0, theme::mix(pal.bg, ev.color, 0.6)), StrokeKind::Inside);
    }
    block_text(p, Rect::from_min_max(r.min + vec2(3.0, 0.0), r.max), &ev.title, ev.start, ev.end, theme::mix(color, pal.bg, 0.12), font, l);
}

/// A session's block. Returns where its pin is, and whether its name is cut off.
fn draw_session(p: &Painter, r: Rect, s: &Session, l: &Look, hot: bool) -> (Option<Rect>, bool) {
    let base = event_color(&s.color).unwrap_or(l.pal.accent);
    let fill = if hot { theme::mix(base, if l.pal.dark { Color32::WHITE } else { Color32::BLACK }, 0.1) } else { base };
    let ink = theme::on_color(fill);
    p.rect_filled(r, 6, fill);
    let mut text = r;
    let pin = (r.width() > 64.0 && r.height() > 17.0 && (s.keep || hot)).then(|| {
        let c = pos2(r.right() - 12.0, r.top() + (r.height() / 2.0).min(12.0));
        theme::icon_in(p, c, if s.keep { icon::PINNED } else { icon::UNPINNED }, 11.0, ink.gamma_multiply(if s.keep { 1.0 } else { 0.8 }));
        text.max.x -= 18.0;
        Rect::from_center_size(c, vec2(22.0, 20.0))
    });
    let cut = block_text(p, text, &s.title, s.start, s.end, ink, bold, l);
    if hot && r.height() >= 28.0 {
        // where to grab it to stretch it
        for y in [r.top() + 3.0, r.bottom() - 3.0] {
            p.rect_filled(Rect::from_center_size(pos2(r.center().x, y), vec2(22.0, 2.0)), 1, ink.gamma_multiply(0.7));
        }
    }
    (pin, cut)
}

/// A name and its time in a block. True if the name is cut off.
#[allow(clippy::too_many_arguments)]
fn block_text(p: &Painter, r: Rect, title: &str, start: NaiveDateTime, end: NaiveDateTime, ink: Color32, face: fn(f32) -> egui::FontId, l: &Look) -> bool {
    let tiny = r.height() < 20.0;
    let inner = r.shrink2(vec2(7.0, if tiny { 0.0 } else { 3.0 }));
    if inner.width() < 6.0 || r.height() < 9.0 {
        return true; // nobody could read it
    }
    let p = p.with_clip_rect(r.intersect(p.clip_rect()));
    let size = if tiny { block_size(r.height()) } else if r.width() > 420.0 { 14.0 } else { 12.5 };
    let measure = |t: &str| p.layout_no_wrap(t.to_string(), face(size), ink).size();
    let time = |t: String| p.layout_no_wrap(t, font(if tiny { size - 0.5 } else { size - 1.0 }), ink.gamma_multiply(0.85));
    let Vec2 { x: full, y: line } = measure(title);
    let rest = time(fmt_minutes(start.hour() * 60 + start.minute(), l.h24));
    let space = r.height() - 4.0 - rest.size().y; // for the name, with the time under it
    if space < line {
        // on one line, with the time if there's room for it
        let room = inner.width() - full - 8.0;
        let g = bidi::galley(&p, title, face(size), ink, inner.width(), 1);
        // (letters hang a bit low in their line, which shows when there's no room around them)
        let (w, y) = (g.size().x, inner.center().y - g.size().y / 2.0 - if tiny { 1.0 } else { 0.0 });
        let line = y + baseline(&g);
        p.galley(pos2(bidi::draw_x(&g, inner.left(), inner.right()), y), g, ink);
        if room > rest.size().x {
            let x = if bidi::starts_rtl(title) { inner.right() - w - 8.0 - rest.size().x } else { inner.left() + w + 8.0 };
            p.galley(pos2(x, line - baseline(&rest)), rest, ink);
        }
        return full > inner.width();
    }
    // (a word that doesn't fit isn't broken up)
    let whole = title.split_whitespace().all(|w| measure(w).x <= inner.width());
    let rows = if whole { ((space / line) as usize).clamp(1, 3) } else { 1 };
    let h = draw_text(&p, title, face(size), ink, inner, rows);
    // from when to when, or just from when
    if let Some(g) = [time(range(start, end, l.h24)), rest].into_iter().find(|g| g.size().x <= inner.width() + 3.0) {
        let x = if bidi::starts_rtl(title) { inner.right() - g.size().x } else { inner.left() };
        p.galley(pos2(x, inner.top() + h), g, ink);
    }
    full > inner.width() * rows as f32
}

/// "What goes here?"
fn add_menu(p: &mut PlanUi, l: &Look, resp: &Response, at: Rect, open: bool, days: &[DayPlan], todo: &mut Vec<Do>) {
    let pal = l.pal;
    let Some(s) = &p.slot else { return };
    let (day, a, b, exact) = (s.day, s.a, s.b, s.exact);
    let id = Id::unique(("plan_slot", day, a));
    let shown = popup(resp, id, at, open).show(|ui| {
        ui.set_width(230.0);
        let time = |m: i64| fmt_minutes((m % 1440) as u32, l.h24);
        let head = if exact { format!("{} – {}  ·  {}", time(a), time(b), fmt_h(b - a)) } else { format!("Add at {}", time(a)) };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new(head).size(12.5).color(pal.dim));
        });
        ui.add_space(2.0);
        list(p.cfg.acts.iter().filter(|a| a.ready()).count()).show(ui, |ui| {
            for act in p.cfg.acts.iter().filter(|a| a.ready()) {
                if menu_row(ui, pal, event_color(&act.color).unwrap_or(pal.accent), act.name.trim(), false).clicked() {
                    // up to the next thing
                    let room = days.iter().find(|d| d.day == day).and_then(|d| gap(p, d, a)).map_or(b, |g| g.1) - a;
                    let len = if exact { b - a } else { usual(act, p.cfg.block as i64).min(room.max(STEP)) };
                    todo.push(Do::Add { act: act.id, start: midnight(day) + Duration::minutes(a), len });
                    ui.close();
                }
            }
        });
    });
    if shown.is_none() {
        p.slot = None;
    }
}

/// How long one session of it is.
fn usual(a: &Activity, block: i64) -> i64 {
    if a.whole || a.when == planner::When::At { a.minutes() } else { a.minutes().min(block) }
}

/// Scrolls `n` menu rows if they are too many. (With a least height, or a menu near the bottom of
/// the window gets squeezed instead of opening upwards.)
fn list(n: usize) -> ScrollArea {
    let high = (n as f32 * 36.0 + 8.0).min(360.0);
    ScrollArea::vertical().max_height(360.0).min_scrolled_height(high)
}

/// A menu next to a block (or wherever there's room for it).
fn popup<'a>(resp: &Response, id: Id, at: Rect, open: bool) -> Popup<'a> {
    Popup::menu(resp)
        .id(id)
        .anchor(at)
        .align(RectAlign::RIGHT_START)
        .align_alternatives(&[RectAlign::LEFT_START, RectAlign::RIGHT_END, RectAlign::LEFT_END, RectAlign::BOTTOM_START, RectAlign::TOP_START, RectAlign::BOTTOM])
        .gap(6.0)
        .open_memory(open.then_some(SetOpenCommand::Bool(true)))
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
}

/// What can be done with a session.
fn session_menu(p: &mut PlanUi, l: &Look, resp: &Response, at: Rect, i: usize, open: bool, todo: &mut Vec<Do>) {
    let pal = l.pal;
    let s = p.plan.sessions[i].clone();
    let shown = popup(resp, Id::unique(("plan_session", s.start)), at, open).show(|ui| {
        const W: f32 = 236.0;
        ui.set_width(W);
        ui.add_space(4.0);
        let g = bidi::galley(ui.painter(), &s.title, bold(14.0), pal.text, W - 16.0, 2);
        let (r, _) = ui.allocate_exact_size(vec2(W, g.size().y), Sense::hover());
        ui.painter().galley(pos2(bidi::left_x(&g, r.left() + 8.0), r.top()), g, pal.text);
        let (r, _) = ui.allocate_exact_size(vec2(W, 18.0), Sense::hover());
        ui.painter().text(r.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, format!("{}  ·  {}", range(s.start, s.end, l.h24), fmt_h(s.minutes())), font(12.5), pal.dim);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let (r, _) = ui.allocate_exact_size(vec2(66.0, 30.0), Sense::hover());
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, "Length", font(13.5), pal.text);
            let mut m = s.minutes();
            let end = p.plan.days.iter().find(|d| s.start >= d.start && s.start < d.end).map_or(s.end, |d| d.end);
            let most = (end - s.start).num_minutes().max(m);
            if length_edit(ui, pal, "len", &mut m, STEP..=most, 12.0, "") {
                todo.push(Do::Length(i, m));
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let mut keep = s.keep;
            if theme::check(ui, &mut keep, "Keep when shuffling").changed() {
                todo.push(Do::Keep(i));
            }
        });
        ui.separator();
        let button = |ui: &mut Ui, ic: &str, text: &str, c: Color32| ui.add(Button::new(RichText::new(format!("  {ic}   {text}")).size(13.5).color(c)).min_size(vec2(W, 32.0))).clicked();
        let act = p.cfg.act(s.act);
        let choices = act.map(|a| a.choices()).unwrap_or_default();
        let others: Vec<&Activity> = p.cfg.acts.iter().filter(|a| a.id != s.act && a.ready()).collect();
        if choices.iter().any(|c| *c != s.title) || !others.is_empty() {
            ui.menu_button(RichText::new(format!("  {}   Change to", icon::REPEAT)).size(13.5), |ui| {
                ui.set_width(210.0);
                list(choices.len() + others.len()).show(ui, |ui| {
                    if let Some(a) = act {
                        let c = event_color(&a.color).unwrap_or(pal.accent);
                        for t in &choices {
                            if menu_row(ui, pal, c, t, *t == s.title).clicked() && *t != s.title {
                                todo.push(Do::Swap(i, a.id, Some(t.clone())));
                                ui.close();
                            }
                        }
                        if !choices.is_empty() && !others.is_empty() {
                            ui.separator();
                        }
                    }
                    for a in &others {
                        if menu_row(ui, pal, event_color(&a.color).unwrap_or(pal.accent), a.name.trim(), false).clicked() {
                            todo.push(Do::Swap(i, a.id, None));
                            ui.close();
                        }
                    }
                });
            });
        }
        if act.is_some() && button(ui, icon::EDIT, "Edit this activity", pal.text) {
            todo.push(Do::Edit(s.act));
            ui.close();
        }
        let del = !ui.ctx().egui_wants_keyboard_input() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace));
        if button(ui, icon::DELETE, "Take it out", pal.danger) || del {
            todo.push(Do::Remove(i));
            ui.close();
        }
    });
    if shown.is_none() {
        p.menu = None;
    }
}
