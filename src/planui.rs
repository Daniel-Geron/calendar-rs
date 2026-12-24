//! The "Plan my days" window: activities in, a schedule out (around your events), then added
//! to a calendar. The scheduling itself is in `planner.rs`.

use crate::app::{App, Modal, Msg};
use crate::auth;
use crate::bidi;
use crate::editor::time_combo;
use crate::model::*;
use crate::planner::{self, Activity, Often, Plan, PlanSettings, When};
use crate::theme::{bold, font, icon};
use chrono::{Duration, Local, NaiveDate, Utc};
use chrono::Timelike;
use egui::{self, Align, Align2, Button, ComboBox, CornerRadius, DragValue, Layout, RichText, Sense, pos2, vec2};
use serde_json::json;

/// Planner window state (kept while the app runs; settings are saved to disk).
pub struct PlanUi {
    pub cfg: PlanSettings,
    pub from: NaiveDate,
    pub result: Option<Plan>,
    pub working: bool,
}

fn color_dot(ui: &mut egui::Ui, id: &str, size: f32) {
    let c = event_color(id).unwrap_or(egui::Color32::GRAY);
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().circle_filled(r.center(), size / 2.0, c);
}

impl App {
    pub fn open_planner(&mut self) {
        let today = self.today;
        let p = self.planner.get_or_insert_with(|| PlanUi { cfg: PlanSettings::load(), from: today, result: None, working: false });
        if p.from < today {
            p.from = today;
        }
        self.popup = None;
        self.modal = Some(Modal::Planner);
    }

    /// The calendar the plan goes into.
    fn plan_target(&self) -> Option<String> {
        let want = self.planner.as_ref().and_then(|p| p.cfg.calendar.clone());
        want.filter(|id| self.calendars.iter().any(|c| &c.id == id && c.writable)).or_else(|| self.default_cal())
    }

    fn plan_bounds(cfg: &PlanSettings, from: NaiveDate) -> (chrono::DateTime<Local>, chrono::DateTime<Local>) {
        let last = from + Duration::days(cfg.days.max(1) as i64 - 1);
        (local_at(from, cfg.day_start as i64), local_at(last, cfg.end_min()))
    }

    pub fn generate_plan(&mut self) {
        let Some(p) = self.planner.as_mut() else { return };
        p.cfg.save();
        let (cfg, from) = (p.cfg.clone(), p.from);
        let now = Local::now().naive_local();
        let seed = planner::new_seed();
        if !cfg.avoid {
            p.result = Some(planner::plan(&cfg, from, &[], now, seed));
            return;
        }
        let (start, end) = Self::plan_bounds(&cfg, from);
        if self.demo {
            // plan around the events already on screen
            let busy: Vec<_> = self
                .events_between(from, end.date_naive())
                .into_iter()
                .filter(|e| !e.all_day && !e.transparent && !e.declined() && e.cal_id != crate::tasks::TASKS_CAL)
                .map(|e| (e.start.naive_local(), e.end.naive_local()))
                .collect();
            if let Some(p) = self.planner.as_mut() {
                p.result = Some(planner::plan(&cfg, from, &busy, now, seed));
            }
            return;
        }
        let target = self.plan_target();
        let cals: Vec<String> = self.calendars.iter().filter(|c| self.cal_visible(c) && c.id != crate::tasks::TASKS_CAL).map(|c| c.id.clone()).collect();
        if let Some(p) = self.planner.as_mut() {
            p.working = true;
        }
        self.spawn(move |api| {
            let mut busy = vec![];
            for c in cals {
                match api.events(&c, start.with_timezone(&Utc), end.with_timezone(&Utc)) {
                    Ok(v) => {
                        for e in v {
                            // the plan being replaced isn't really busy time
                            // (one already under way stays: only upcoming ones get replaced)
                            let replaced = cfg.replace && e.planned && Some(&c) == target.as_ref() && e.start.naive_local() >= now;
                            if !(e.all_day || e.transparent || e.declined() || replaced) {
                                busy.push((e.start.naive_local(), e.end.naive_local()));
                            }
                        }
                    }
                    Err(e) if e == auth::REAUTH || e.starts_with("Network error") => return Msg::Planned(Err(e)),
                    Err(_) => {} // e.g. a subscribed calendar that went away
                }
            }
            Msg::Planned(Ok(planner::plan(&cfg, from, &busy, now, seed)))
        });
    }

    fn add_plan(&mut self) {
        let Some(target) = self.plan_target() else { return };
        let Some(p) = self.planner.as_mut() else { return };
        let Some(plan) = p.result.clone() else { return };
        let replace = p.cfg.replace;
        let remind = p.cfg.remind;
        let (start, end) = Self::plan_bounds(&p.cfg, plan.from);
        let bodies: Vec<_> = plan
            .sessions
            .iter()
            .map(|s| {
                let (a, b) = (to_local(s.start), to_local(s.end));
                json!({
                    "summary": s.title,
                    "description": "Planned with the day planner",
                    "start": crate::api::time_json(false, &a),
                    "end": crate::api::time_json(false, &b),
                    "colorId": s.color,
                    "reminders": remind.json(),
                    "extendedProperties": { "private": { planner::TAG: "1" } },
                })
            })
            .collect();
        if self.demo {
            for (i, s) in plan.sessions.iter().enumerate() {
                self.insert_local(Event {
                    id: format!("plan{i}"),
                    cal_id: target.clone(),
                    title: s.title.clone(),
                    color_id: Some(s.color.clone()),
                    start: to_local(s.start),
                    end: to_local(s.end),
                    planned: true,
                    ..Default::default()
                });
            }
            self.modal = None;
            self.go_to(plan.from);
            let ids = (0..plan.sessions.len()).map(|i| format!("plan{i}")).collect();
            self.notify_undo(&format!("Added {} events", plan.sessions.len()), crate::app::Undo::Plan { cal: target, added: ids, removed: vec![] });
            return;
        }
        p.working = true;
        // only replace what hasn't happened yet
        let min = start.max(Local::now());
        self.spawn(move |api| {
            let r = (|| {
                let mut removed = vec![];
                if replace {
                    for e in api.planned_events(&target, min.with_timezone(&Utc), end.with_timezone(&Utc))? {
                        if e.start >= min {
                            api.delete(&target, &e.id)?;
                            removed.push(e);
                        }
                    }
                }
                let mut added = vec![];
                for b in &bodies {
                    added.push(api.insert(&target, b)?.id);
                }
                Ok((added, removed))
            })();
            Msg::PlanAdded { cal: target, from: plan.from, result: r }
        });
    }

    pub fn on_planned(&mut self, r: Result<Plan, String>) {
        if let Some(p) = self.planner.as_mut() {
            p.working = false;
        }
        match r {
            Ok(plan) => {
                if let Some(p) = self.planner.as_mut() {
                    p.result = Some(plan);
                }
            }
            Err(e) => self.save_failed(e),
        }
    }

    pub fn on_plan_added(&mut self, cal: String, from: NaiveDate, r: Result<(Vec<String>, Vec<Event>), String>) {
        if let Some(p) = self.planner.as_mut() {
            p.working = false;
        }
        self.loaded.retain(|(c, _)| *c != cal);
        match r {
            Ok((ids, old)) => {
                let (added, removed) = (ids.len(), old.len());
                if let Some(p) = self.planner.as_mut() {
                    p.result = None;
                }
                if matches!(self.modal, Some(Modal::Planner)) {
                    self.modal = None;
                }
                self.go_to(from);
                let s = if added == 1 { "" } else { "s" };
                let msg = if removed > 0 { format!("Added {added} event{s} (replaced {removed} planned before)") } else { format!("Added {added} event{s}") };
                self.notify_undo(&msg, crate::app::Undo::Plan { cal, added: ids, removed: old });
                if self.settings.notifications {
                    crate::notify::poke_agent();
                }
            }
            Err(e) => self.save_failed(e),
        }
    }

    /// Undo "Add to calendar": delete what was added, bring back what it replaced.
    pub fn undo_plan(&mut self, cal: String, added: Vec<String>, removed: Vec<Event>) {
        for id in &added {
            self.remove_local(&(cal.clone(), id.clone()));
        }
        for e in &removed {
            self.insert_local(e.clone());
        }
        self.notify("Plan removed".into());
        if self.demo {
            return;
        }
        self.spawn(move |api| {
            let r = (|| {
                for id in &added {
                    api.delete(&cal, id)?;
                }
                for e in &removed {
                    api.restore(e)?;
                }
                Ok(None)
            })();
            Msg::Saved { result: r, old: None, refetch: vec![cal] }
        });
    }

    // ------------------------------------------------------------------ UI

    pub fn planner_ui(&mut self, ui: &mut egui::Ui, keep: &mut bool) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let today = self.today;
        let max_h = ui.ctx().content_rect().height() - 120.0;
        let writable: Vec<(String, String)> = self.calendars.iter().filter(|c| c.writable).map(|c| (c.id.clone(), c.name.clone())).collect();
        let target = self.plan_target();
        let Some(p) = self.planner.as_mut() else {
            *keep = false;
            return;
        };
        let mut generate = false;
        let mut add = false;
        ui.set_width(820.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Plan my days").size(20.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::app::icon_button(ui, icon::CLOSE, "Close (Esc)").clicked() {
                    *keep = false;
                }
            });
        });
        ui.label(
            RichText::new("List what you like to do. Every day gets a different mix, fitted around your events. Shuffle until you like it, then add it to your calendar.")
                .size(12.0)
                .color(pal.dim),
        );
        ui.add_space(6.0);
        {
            let c = &mut p.cfg;
            // ---- when
            ui.label(RichText::new("When").font(bold(14.0)));
            ui.horizontal(|ui| {
                if ui.add_enabled(p.from > today, Button::new(icon::LEFT)).on_hover_text("Previous day").clicked() {
                    p.from -= Duration::days(1);
                }
                let label = if p.from == today { format!("Today, {}", p.from.format("%b %-d")) } else { p.from.format("%a, %b %-d").to_string() };
                ui.add_sized(vec2(120.0, 20.0), egui::Label::new(RichText::new(label).size(14.0)));
                if ui.button(icon::RIGHT).on_hover_text("Next day").clicked() {
                    p.from += Duration::days(1);
                }
                if p.from != today && ui.button("Today").clicked() {
                    p.from = today;
                }
                ui.add_space(10.0);
                ui.label("for");
                let unit = if c.days == 1 { " day" } else { " days" };
                ui.add(DragValue::new(&mut c.days).range(1..=62).suffix(unit));
                ui.add_space(10.0);
                ui.label("from");
                time_combo(ui, "plan_ds", &mut c.day_start, None, h24);
                ui.label("to");
                time_combo(ui, "plan_de", &mut c.day_end, None, h24);
            });
            ui.add_space(10.0);

            // ---- activities
            ui.label(RichText::new("What").font(bold(14.0)));
            let mut remove = None;
            egui::ScrollArea::vertical().id_salt("plan_acts_scroll").max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                for (i, a) in c.acts.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        // color
                        let name = EVENT_COLORS.iter().find(|x| x.0 == a.color).map_or("?", |x| x.1);
                        let dot = event_color(&a.color).unwrap_or(egui::Color32::GRAY);
                        ComboBox::from_id_salt(("plan_color", i)).selected_text("").width(14.0).icon(move |ui, rect, _, _| {
                            ui.painter().circle_filled(rect.center(), 7.0, dot);
                        }).show_ui(ui, |ui| {
                            for (id, name, col) in EVENT_COLORS {
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 6.0, rgb(col));
                                    ui.selectable_value(&mut a.color, id.to_string(), name);
                                });
                            }
                        }).response.on_hover_text(format!("Color: {name}"));
                        ui.allocate_ui_with_layout(vec2(210.0, 24.0), Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_width(210.0);
                            bidi::text_edit(ui, &mut a.name, font(14.0), false, &format!("plan_name{i}"), |t| t.desired_width(210.0).hint_text("e.g. Gaming"));
                        });
                        ui.label("about");
                        ui.add(DragValue::new(&mut a.hours).range(0.25..=16.0).speed(0.25).fixed_decimals(2).custom_formatter(|v, _| planner::fmt_h((v * 60.0).round() as i64)).custom_parser(|t| {
                            let t = t.trim().trim_end_matches('h').trim();
                            t.parse::<f64>().ok()
                        }));
                        ComboBox::from_id_salt(("plan_often", i)).selected_text(a.often.label()).width(110.0).show_ui(ui, |ui| {
                            for (o, l) in Often::ALL {
                                ui.selectable_value(&mut a.often, o, l);
                            }
                        });
                        ComboBox::from_id_salt(("plan_when", i)).selected_text(a.when.label()).width(96.0).show_ui(ui, |ui| {
                            for (w, l) in When::ALL {
                                ui.selectable_value(&mut a.when, w, l);
                            }
                        });
                        if ui.small_button(icon::DELETE).on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                    // "pick one of" list: hidden behind a link until it's used
                    let open_id = ui.make_persistent_id(("plan_opts_open", i));
                    let open = !a.options.trim().is_empty() || ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
                    ui.horizontal(|ui| {
                        ui.add_space(34.0);
                        if open {
                            ui.label(RichText::new("Pick one of").size(12.0).color(pal.dim));
                            bidi::text_edit(ui, &mut a.options, font(13.0), false, &format!("plan_opts{i}"), |t| {
                                t.desired_width(380.0).hint_text("e.g. different games: Game A, Game B, Game C")
                            });
                        } else if ui
                            .add(egui::Label::new(RichText::new("+ Pick one of a few (e.g. different games)").size(12.0).color(pal.dim)).sense(Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Each session will be one of them, so the days don't all look the same")
                            .clicked()
                        {
                            ui.data_mut(|d| d.insert_temp(open_id, true));
                        }
                    });
                    ui.add_space(4.0);
                }
            });
            if let Some(i) = remove {
                c.acts.remove(i);
            }
            if ui.button(format!("{}  Add activity", icon::ADD)).clicked() {
                let used: Vec<String> = c.acts.iter().map(|a| a.color.clone()).collect();
                let color = EVENT_COLORS.iter().map(|x| x.0.to_string()).find(|x| !used.contains(x)).unwrap_or_else(|| "7".into());
                c.acts.push(Activity { color, ..Activity::new("", 1.0, Often::Daily, When::Any, "7") });
            }
            ui.add_space(4.0);
            egui::CollapsingHeader::new("More settings").id_salt("plan_more").show(ui, |ui| {
                crate::theme::check(ui, &mut c.vary, "Make each day different")
                    .on_hover_text("Varies how long each activity runs and the order. Off: exactly the hours given, in the same order");
                ui.horizontal(|ui| {
                    ui.label("At most");
                    let mut hours = c.max_day as f64 / 60.0;
                    if ui.add(DragValue::new(&mut hours).range(0.5..=24.0).speed(0.25).fixed_decimals(1).suffix(" h")).changed() {
                        c.max_day = ((hours * 4.0).round() * 15.0) as u32;
                    }
                    ui.label("a day.  Sessions of");
                    ui.add(DragValue::new(&mut c.block).range(15..=240).speed(1.0).suffix(" min"));
                    ui.label("with");
                    ui.add(DragValue::new(&mut c.brk).range(0..=60).speed(1.0).suffix(" min"));
                    ui.label("breaks.");
                    ComboBox::from_id_salt("plan_layout").selected_text(if c.spread { "Spread out" } else { "Packed early" }).width(110.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut c.spread, false, "Packed early");
                        ui.selectable_value(&mut c.spread, true, "Spread out");
                    });
                });
                ui.horizontal(|ui| {
                    crate::theme::check(ui, &mut c.avoid, "Plan around my events");
                    crate::theme::check(ui, &mut c.replace, "Replace what I planned before")
                        .on_hover_text("Deletes upcoming events this planner added in the same days, so planning again doesn't make duplicates");
                    ui.add_space(10.0);
                    ui.label("Notify me:");
                    ComboBox::from_id_salt("plan_remind").selected_text(c.remind.label()).width(130.0).show_ui(ui, |ui| {
                        for (r, l) in planner::Remind::ALL {
                            ui.selectable_value(&mut c.remind, r, l);
                        }
                    });
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can = c.acts.iter().any(|a| !a.name.trim().is_empty()) && !p.working;
                let label = if p.result.is_some() { "Shuffle" } else { "Make a plan" };
                if ui.add_enabled(can, Button::new(RichText::new(label).color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16)).min_size(vec2(150.0, 32.0))).clicked() {
                    generate = true;
                }
                if p.working {
                    ui.add(egui::Spinner::new().size(16.0));
                }
            });

        }
        // ---- result (scrolls in the room that's left)
        let mut drop_session = None;
        if let Some(plan) = &p.result {
            ui.add_space(6.0);
            ui.separator();
            let room = (max_h - ui.min_rect().height() - 40.0).max(150.0);
            egui::ScrollArea::vertical().id_salt("plan_result").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
                for n in &plan.notes {
                    ui.label(RichText::new(format!("⚠  {n}")).size(13.0).color(egui::Color32::from_rgb(0xe3, 0x74, 0x00)));
                }
                for d in &plan.days {
                    let sess: Vec<&planner::Session> = plan.sessions.iter().filter(|s| s.start >= d.start && s.start < d.end).collect();
                    let total: i64 = sess.iter().map(|s| (s.end - s.start).num_minutes()).sum();
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("{}   ·   {} planned", d.day.format("%A, %B %-d"), planner::fmt_h(total))).font(bold(13.5)));
                    // timeline bar
                    let w = ui.available_width();
                    let (r, _) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
                    let pt = ui.painter();
                    pt.rect_filled(r, 6, pal.hover);
                    let span = (d.end - d.start).num_minutes().max(1) as f32;
                    let x = |t: chrono::NaiveDateTime| r.left() + (t - d.start).num_minutes() as f32 / span * r.width();
                    let now = Local::now().naive_local();
                    if now > d.start {
                        let pr = egui::Rect::from_min_max(r.min, pos2(x(now.min(d.end)), r.bottom()));
                        pt.rect_filled(pr, 6, crate::theme::mix(pal.hover, pal.bg, 0.6));
                        if pr.width() > 60.0 {
                            pt.text(pr.center(), Align2::CENTER_CENTER, "past", font(11.0), pal.dim);
                        }
                    }
                    for (bs, be) in &d.busy {
                        let br = egui::Rect::from_min_max(pos2(x(*bs), r.top()), pos2(x(*be), r.bottom()));
                        pt.rect_filled(br, 2, theme_busy(pal.dark));
                    }
                    for s in &sess {
                        let sr = egui::Rect::from_min_max(pos2(x(s.start) + 1.0, r.top() + 2.0), pos2(x(s.end) - 1.0, r.bottom() - 2.0));
                        let col = event_color(&s.color).unwrap_or(pal.accent);
                        pt.rect_filled(sr, 4, col);
                        let resp = ui.interact(sr, ui.scope_id().with(("plan_s", s.start)), Sense::click());
                        if resp.hovered() {
                            pt.rect_stroke(sr, 4, egui::Stroke::new(1.5, pal.text), egui::StrokeKind::Inside);
                        }
                        let resp = resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("{}\n{}\nClick to leave it out", s.title, fmt_time_range(&to_local(s.start), &to_local(s.end), h24)));
                        if resp.clicked() {
                            drop_session = Some(s.start);
                        }
                        if sr.width() > 36.0 {
                            let g = bidi::galley(pt, &s.title, font(11.5), crate::theme::on_color(col), sr.width() - 6.0, 1);
                            let gy = sr.center().y - g.size().y / 2.0;
                            pt.with_clip_rect(sr).galley(pos2(sr.left() + 4.0, gy), g, crate::theme::on_color(col));
                        }
                    }
                    // hour ticks
                    let mut t = d.start;
                    while t <= d.end {
                        if t.minute() == 0 && t.hour() % 3 == 0 {
                            pt.text(pos2(x(t), r.bottom() + 1.0), Align2::CENTER_TOP, fmt_minutes(t.hour() * 60, h24), font(10.0), pal.dim);
                        }
                        t += Duration::minutes(15);
                    }
                    ui.add_space(14.0);
                    // list
                    ui.horizontal_wrapped(|ui| {
                        for s in &sess {
                            color_dot(ui, &s.color, 9.0);
                            ui.label(RichText::new(format!("{} {}", fmt_time(&to_local(s.start), h24), s.title)).size(12.5));
                            ui.add_space(8.0);
                        }
                        if sess.is_empty() {
                            ui.label(RichText::new("Nothing fits this day").size(12.5).color(pal.dim));
                        }
                    });
                }
            });
        }

        if let (Some(t), Some(plan)) = (drop_session, p.result.as_mut()) {
            plan.sessions.retain(|s| s.start != t);
        }

        // ---- footer: where to add it
        if let Some(plan) = &p.result {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Add to");
                let name = writable.iter().find(|w| Some(&w.0) == target.as_ref()).map_or("?".to_string(), |w| w.1.clone());
                ComboBox::from_id_salt("plan_cal").selected_text(name).width(180.0).show_ui(ui, |ui| {
                    for (id, n) in &writable {
                        if ui.selectable_label(target.as_ref() == Some(id), n).clicked() {
                            p.cfg.calendar = Some(id.clone());
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let n = plan.sessions.len();
                    let can = n > 0 && !p.working && target.is_some();
                    let label = format!("Add {n} event{} to calendar", if n == 1 { "" } else { "s" });
                    if ui.add_enabled(can, Button::new(RichText::new(label).color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16)).min_size(vec2(180.0, 32.0))).clicked() {
                        add = true;
                    }
                });
            });
        }
        if !*keep {
            p.cfg.save();
        }
        if generate {
            self.generate_plan();
        }
        if add {
            if let Some(p) = self.planner.as_mut() {
                p.cfg.save();
            }
            self.add_plan();
        }
    }
}

fn theme_busy(dark: bool) -> egui::Color32 {
    if dark { egui::Color32::from_gray(80) } else { egui::Color32::from_gray(190) }
}

fn to_local(t: chrono::NaiveDateTime) -> chrono::DateTime<Local> {
    local_at(t.date(), (t - t.date().and_hms_opt(0, 0, 0).unwrap_or(t)).num_minutes())
}
