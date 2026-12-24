//! The full event editor (create / edit / duplicate), modelled on Google Calendar's
//! "More options" page: time, repeat (with custom rules), Meet, location, notifications,
//! busy/free, visibility, calendar and color, description, and guests with permissions.

use crate::api;
use crate::app::{App, Msg, SaveReq, ScopeDialog, ScopedOp};
use crate::model::*;
use crate::recur::{self, End, Freq, Rule};
use crate::theme::{self, bold, icon};
use crate::views;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Utc};
use egui::{self, Align, Button, Color32, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, RichText, Sense, Stroke, TextEdit, vec2};
use serde_json::{Value, json};

#[derive(Clone)]
pub struct Editor {
    pub key: Option<EvKey>,
    /// The event as it was when the editor opened (None for new events).
    pub orig: Option<Event>,
    pub orig_cal: String,
    pub cal_id: String,
    pub title: String,
    pub location: String,
    pub description: String,
    pub all_day: bool,
    pub sd: NaiveDate,
    pub sm: u32,
    /// end date; inclusive for all-day events (as shown in the UI)
    pub ed: NaiveDate,
    pub em: u32,
    pub color_id: Option<String>,
    /// 0 none, 1 start date, 2 end date, 3 repeat-until date
    pub picker: u8,
    pub picker_month: NaiveDate,
    pub first_frame: bool,
    pub error: Option<String>,
    // repeat
    pub rule: Option<Rule>,
    pub orig_rule: Option<Rule>,
    /// Non-RRULE recurrence lines of the series (EXDATE, RDATE) kept as-is.
    pub other_rec: Vec<String>,
    /// Waiting for the series master to know the current rule.
    pub rule_loading: bool,
    pub custom: bool,
    // notifications
    pub use_default_rem: bool,
    pub reminders: Vec<Reminder>,
    // guests
    pub guests: Vec<Attendee>,
    pub guest_input: String,
    pub guests_can_modify: bool,
    pub guests_can_invite: bool,
    pub guests_can_see: bool,
    // conferencing
    pub meet: Option<String>,
    pub add_meet: bool,
    pub remove_meet: bool,
    // other
    pub transparent: bool,
    pub visibility: String,
    // attachments
    pub attachments: Vec<Attachment>,
    pub uploading: usize,
    pub want_attach: bool,
    // task mode
    pub task: bool,
    pub task_list: String,
    pub task_target: Option<crate::taskui::TaskTarget>,
    /// Editing a Google task: take it out of Google Tasks until its date and time.
    pub task_hide: bool,
    /// "Convert to task": the event this task is made from.
    pub convert_from: Option<Event>,
    /// Remove that event once the task is saved.
    pub convert_remove: bool,
    /// Days the converted series skipped (its EXDATEs): the task skips them too.
    pub task_skip: Vec<NaiveDate>,
    /// The content when the editor opened (`content()`), to tell whether anything was changed.
    pub opened_as: String,
}

impl Editor {
    /// Everything that can be edited, except the repeat rule (it may load after opening).
    fn content(&self) -> String {
        format!(
            "{:?}",
            (
                (&self.title, &self.location, &self.description, &self.guest_input, &self.cal_id, &self.task_list),
                (self.all_day, self.sd, self.sm, self.ed, self.em, &self.color_id, self.task, self.task_hide),
                (self.use_default_rem, &self.reminders, &self.guests, &self.attachments),
                (self.guests_can_modify, self.guests_can_invite, self.guests_can_see),
                (self.add_meet, self.remove_meet, self.transparent, &self.visibility, self.convert_remove),
            )
        )
    }

    /// Closing it now would lose something.
    fn has_changes(&self) -> bool {
        if self.key.is_none() { !self.is_blank() } else { self.rule != self.orig_rule || self.content() != self.opened_as }
    }

    /// A new event or task with nothing entered (only the prefilled date, time and calendar).
    pub(crate) fn is_blank(&self) -> bool {
        self.key.is_none()
            && self.task_target.is_none()
            && [&self.title, &self.location, &self.description, &self.guest_input].iter().all(|t| t.trim().is_empty())
            && self.guests.is_empty()
            && self.attachments.is_empty()
            && self.uploading == 0
            && !self.add_meet
    }
}

const UNITS: [(i64, &str); 4] = [(10080, "weeks"), (1440, "days"), (60, "hours"), (1, "minutes")];

fn split_minutes(m: i64) -> (i64, i64) {
    for (u, _) in UNITS {
        if m >= u && m % u == 0 {
            return (m / u, u);
        }
    }
    (m, 1)
}

pub fn describe_reminder(r: &Reminder) -> String {
    let (n, u) = split_minutes(r.minutes);
    let unit = UNITS.iter().find(|x| x.0 == u).map(|x| x.1).unwrap_or("minutes");
    let unit = if n == 1 { unit.trim_end_matches('s') } else { unit };
    let what = if r.method == "email" { "Email" } else { "Notification" };
    if r.minutes == 0 { format!("{what} at start") } else { format!("{what} {n} {unit} before") }
}

fn random_id() -> String {
    let mut b = [0u8; 12];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn time_combo(ui: &mut egui::Ui, id: &str, v: &mut u32, base: Option<u32>, h24: bool) {
    ComboBox::from_id_salt(id)
        .selected_text(fmt_minutes(*v, h24))
        .width(if base.is_some() { 150.0 } else { 96.0 })
        .height(300.0)
        .show_ui(ui, |ui| {
            let start = base.map(|b| b + 15 - b % 15).unwrap_or(0);
            let jump = just_opened(ui).then_some(*v / 15 * 15);
            for m in (start..24 * 60).step_by(15) {
                let mut label = fmt_minutes(m, h24);
                if let Some(b) = base {
                    label = format!("{label}  ({})", fmt_duration((m - b) as i64));
                }
                let r = ui.selectable_value(v, m, label);
                if jump == Some(m) {
                    ui.scroll_to_rect_animation(r.rect, Some(Align::Center), egui::style::ScrollAnimation::none());
                }
            }
        });
}

/// True in the first frames `ui` (a dropdown's list) is on screen: time to scroll to what's
/// chosen in it.
pub fn just_opened(ui: &egui::Ui) -> bool {
    let (key, now) = (ui.scope_id().with("opened"), ui.ctx().cumulative_frame_nr());
    let first = ui.ctx().data(|d| d.get_temp::<(u64, u64)>(key)).filter(|(_, last)| now <= last + 1).map_or(now, |x| x.0);
    ui.ctx().data_mut(|d| d.insert_temp(key, (first, now)));
    // (the very first one only measures the list)
    now <= first + 1
}

/// Rule lines of a series master (`recurrence` array).
pub fn master_lines(master: &Value) -> Vec<String> {
    master["recurrence"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

impl App {
    pub fn blank_editor(&self, cal: String, start: DateTime<Local>, end: DateTime<Local>, all_day: bool) -> Editor {
        let ed = if all_day { (end - Duration::days(1)).date_naive().max(start.date_naive()) } else { end.date_naive() };
        Editor {
            key: None,
            orig: None,
            orig_cal: cal.clone(),
            cal_id: cal,
            title: String::new(),
            location: String::new(),
            description: String::new(),
            all_day,
            sd: start.date_naive(),
            sm: minute_of_day(&start),
            ed,
            em: minute_of_day(&end),
            color_id: None,
            picker: 0,
            picker_month: month_start(ym_of(start.date_naive())),
            first_frame: true,
            error: None,
            rule: None,
            orig_rule: None,
            other_rec: vec![],
            rule_loading: false,
            custom: false,
            use_default_rem: true,
            reminders: vec![],
            guests: vec![],
            guest_input: String::new(),
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see: true,
            meet: None,
            add_meet: false,
            remove_meet: false,
            transparent: all_day,
            visibility: "default".into(),
            attachments: vec![],
            uploading: 0,
            want_attach: false,
            task: false,
            task_list: self.default_task_list(),
            task_target: None,
            task_hide: false,
            convert_from: None,
            convert_remove: false,
            task_skip: vec![],
            opened_as: String::new(),
        }
    }

    fn editor_from(&self, ev: &Event) -> Editor {
        let mut e = self.blank_editor(ev.cal_id.clone(), ev.start, ev.end, ev.all_day);
        e.title = ev.title.clone();
        e.location = ev.location.clone();
        e.description = strip_html(&ev.description);
        e.ed = if ev.all_day { ev.last_date() } else { ev.end.date_naive() };
        e.color_id = ev.color_id.clone();
        e.use_default_rem = ev.use_default_reminders;
        e.reminders = ev.reminders.clone();
        e.guests = ev.attendees.clone();
        e.guests_can_modify = ev.guests_can_modify;
        e.guests_can_invite = ev.guests_can_invite;
        e.guests_can_see = ev.guests_can_see;
        e.meet = ev.meet.clone();
        e.transparent = ev.transparent;
        e.visibility = if ev.visibility.is_empty() { "default".into() } else { ev.visibility.clone() };
        e.attachments = ev.attachments.clone();
        e
    }

    pub fn open_edit(&mut self, ev: &Event) {
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return self.open_task_editor(ev, false, false);
        }
        self.popup = None;
        let mut e = self.editor_from(ev);
        e.key = Some(ev.key());
        e.orig = Some(ev.clone());
        if let Some(sid) = &ev.recurring_event_id {
            let mk = (ev.cal_id.clone(), sid.clone());
            if let Some(m) = self.masters.get(&mk) {
                fill_rule(&mut e, m);
            } else {
                e.rule_loading = true;
                self.fetch_master(mk);
            }
        }
        self.editor = Some(e);
    }

    pub fn open_duplicate(&mut self, ev: &Event) {
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return;
        }
        self.popup = None;
        let mut e = self.editor_from(ev);
        if !self.cal(&ev.cal_id).is_some_and(|c| c.writable) {
            if let Some(c) = self.default_cal() {
                e.cal_id = c.clone();
                e.orig_cal = c;
            }
        }
        // a copy gets its own Meet link and no responses
        e.meet = None;
        e.add_meet = ev.meet.is_some();
        for g in &mut e.guests {
            g.status = "needsAction".into();
        }
        e.guests.retain(|g| !g.is_self);
        if let Some(sid) = &ev.recurring_event_id {
            if let Some(m) = self.masters.get(&(ev.cal_id.clone(), sid.clone())) {
                fill_rule(&mut e, m);
                e.orig_rule = None;
                e.other_rec.clear();
            }
        }
        self.editor = Some(e);
    }

    pub fn fetch_master(&mut self, key: EvKey) {
        if self.demo || self.masters.contains_key(&key) || !self.master_pending.insert(key.clone()) {
            return;
        }
        self.spawn(move |api| {
            let result = api.get_raw(&key.0, &key.1);
            Msg::Master { key, result }
        });
    }

    // ------------------------------------------------------------------ saving

    pub(crate) fn editor_times(ed: &Editor) -> (DateTime<Local>, DateTime<Local>) {
        if ed.all_day {
            (local_midnight(ed.sd), local_midnight(ed.ed + Duration::days(1)))
        } else {
            (local_at(ed.sd, ed.sm as i64), local_at(ed.ed, ed.em as i64))
        }
    }

    /// Validates the editor and sends it. Returns false if the editor should stay open.
    pub fn save_editor(&mut self, ed: &mut Editor) -> bool {
        if ed.task {
            if ed.rule_loading {
                ed.error = Some("Still loading the repeat settings…".into());
                return false;
            }
            let ok = self.save_task(ed);
            if ok {
                if let Some(ev) = ed.convert_from.take() {
                    self.finish_convert(ev, ed.convert_remove, ed.rule.is_some());
                }
            }
            return ok;
        }
        if ed.uploading > 0 {
            ed.error = Some("Wait for the attachment to finish uploading.".into());
            return false;
        }
        let (start, end) = Self::editor_times(ed);
        if end < start || (ed.all_day && ed.ed < ed.sd) {
            ed.error = Some("The event ends before it starts.".into());
            return false;
        }
        if ed.rule_loading {
            ed.error = Some("Still loading the repeat settings…".into());
            return false;
        }
        if let Some(r) = &ed.rule {
            if r.freq == Freq::Weekly && r.byday.is_empty() {
                ed.error = Some("Pick at least one day of the week to repeat on.".into());
                return false;
            }
        }
        let tz = self.cal(&ed.cal_id).and_then(|c| c.time_zone.clone());
        let tz_ref = if ed.rule.is_some() { tz.as_deref() } else { None };
        let mut body = json!({
            "summary": ed.title.trim(),
            "location": ed.location.trim(),
            "description": ed.description,
            "start": api::time_json_tz(ed.all_day, &start, tz_ref),
            "end": api::time_json_tz(ed.all_day, &end, tz_ref),
            "colorId": ed.color_id.clone().map(Value::String).unwrap_or(Value::Null),
            "reminders": api::reminders_json(ed.use_default_rem, &ed.reminders),
            "transparency": if ed.transparent { "transparent" } else { "opaque" },
            "visibility": ed.visibility,
            "guestsCanModify": ed.guests_can_modify,
            "guestsCanInviteOthers": ed.guests_can_invite,
            "guestsCanSeeOtherGuests": ed.guests_can_see,
            "attendees": ed.guests.iter().map(|g| {
                let mut a = json!({ "email": g.email, "optional": g.optional });
                if g.status != "needsAction" || g.is_self {
                    a["responseStatus"] = json!(g.status);
                }
                a
            }).collect::<Vec<_>>(),
        });
        if !ed.attachments.is_empty() || ed.orig.as_ref().is_some_and(|o| !o.attachments.is_empty()) {
            body["attachments"] = api::attachments_json(&ed.attachments);
        }
        if ed.add_meet {
            body["conferenceData"] = json!({
                "createRequest": { "requestId": random_id(), "conferenceSolutionKey": { "type": "hangoutsMeet" } }
            });
        } else if ed.remove_meet {
            body["conferenceData"] = Value::Null;
        }
        let rule_changed = ed.rule != ed.orig_rule;
        let rec_lines = |all_day: bool| -> Vec<String> {
            match &ed.rule {
                Some(r) => {
                    let mut v = vec![r.to_rrule(all_day)];
                    v.extend(ed.other_rec.iter().cloned());
                    v
                }
                None => vec![],
            }
        };

        // Optimistic local copy so the UI updates immediately.
        let mut local = ed.orig.clone().unwrap_or_else(|| Event {
            id: format!("local-{}", Utc::now().timestamp_nanos_opt().unwrap_or(0)),
            self_organizer: true,
            ..Default::default()
        });
        let old_key = local.key();
        local.cal_id = ed.cal_id.clone();
        local.title = ed.title.trim().to_string();
        local.location = ed.location.trim().to_string();
        local.description = ed.description.clone();
        local.all_day = ed.all_day;
        local.start = start;
        local.end = end;
        local.color_id = ed.color_id.clone();
        local.use_default_reminders = ed.use_default_rem;
        local.reminders = ed.reminders.clone();
        local.attendees = ed.guests.clone();
        local.transparent = ed.transparent;
        local.visibility = ed.visibility.clone();
        local.guests_can_modify = ed.guests_can_modify;
        local.guests_can_invite = ed.guests_can_invite;
        local.guests_can_see = ed.guests_can_see;
        local.attachments = ed.attachments.clone();
        if ed.remove_meet {
            local.meet = None;
        }

        // Instance of a recurring series: ask which occurrences to change.
        if let Some(orig) = ed.orig.clone().filter(|o| o.recurring()) {
            let mut body = body;
            if ed.cal_id != orig.cal_id {
                ed.error = Some("Recurring events can't be moved to another calendar here.".into());
                return false;
            }
            let new_rec = rule_changed.then(|| rec_lines(ed.all_day));
            if new_rec.is_some() {
                body["start"] = api::time_json_tz(ed.all_day, &start, tz.as_deref());
                body["end"] = api::time_json_tz(ed.all_day, &end, tz.as_deref());
            }
            self.scope = Some(ScopeDialog {
                ev: orig,
                op: ScopedOp::Save(Box::new(SaveReq { body, new_rec, start, end, all_day: ed.all_day, local: Box::new(local) })),
                allow_this: !rule_changed,
                choice: if rule_changed { crate::app::Scope::Following } else { crate::app::Scope::This },
            });
            return true;
        }

        if ed.rule.is_some() && (rule_changed || ed.orig.is_none()) {
            body["recurrence"] = json!(rec_lines(ed.all_day));
        }
        let becomes_series = body.get("recurrence").is_some();

        self.remove_local(&old_key);
        if !becomes_series || self.demo {
            self.insert_local(local.clone());
        }
        if self.demo {
            return true;
        }
        let new_key = local.key();
        let dest = ed.cal_id.clone();
        let refetch = vec![ed.orig_cal.clone(), dest.clone()];
        match ed.key.clone() {
            None => {
                let body = strip_nulls(body);
                let note = if becomes_series { "Recurring event created" } else { "Event created" };
                self.notify(note.into());
                self.mutate(Some(new_key), refetch, move |api| {
                    let e = api.insert(&dest, &body)?;
                    Ok(if becomes_series { None } else { Some(e) })
                });
            }
            Some((cal, id)) => {
                let moved = cal != dest;
                self.notify("Event saved".into());
                self.mutate(Some(new_key), refetch, move |api| {
                    let mut id = id;
                    if moved {
                        id = api.move_to(&cal, &id, &dest)?.id;
                    }
                    let e = api.patch(&dest, &id, &body)?;
                    Ok(if becomes_series { None } else { Some(e) })
                });
            }
        }
        true
    }

    // ------------------------------------------------------------------ UI

    pub fn editor_ui(&mut self, ctx: &egui::Context) {
        let Some(mut ed) = self.editor.take() else { return };
        if ed.opened_as.is_empty() {
            ed.opened_as = ed.content();
        }
        // series rule arrived?
        if ed.rule_loading {
            if let Some(o) = ed.orig.as_ref().or(ed.convert_from.as_ref()) {
                if let Some(m) = o.recurring_event_id.as_ref().and_then(|s| self.masters.get(&(o.cal_id.clone(), s.clone()))) {
                    if ed.task {
                        fill_rule_for_task(&mut ed, &m.clone());
                    } else {
                        fill_rule(&mut ed, &m.clone());
                    }
                    ed.rule_loading = false;
                } else if o.recurring_event_id.as_ref().is_some_and(|s| !self.master_pending.contains(&(o.cal_id.clone(), s.clone()))) {
                    // fetch failed: treat the rule as unknown but unchanged
                    ed.rule_loading = false;
                }
            }
        }
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let monday = self.settings.week_starts_monday;
        let writable: Vec<Calendar> = self.calendars.iter().filter(|c| c.writable).cloned().collect();
        let mut keep = true;
        let mut save = false;
        let screen = ctx.content_rect();
        let wide = screen.width() > 900.0 && !ed.task;
        let w = if ed.task { 560.0f32.min(screen.width() - 60.0) } else if wide { 860.0 } else { (screen.width() - 60.0).max(420.0) };

        let resp = egui::Modal::new(Id::unique("editor"))
            .frame(
                Frame::popup(&ctx.global_style())
                    .fill(pal.bg)
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.horizontal(|ui| {
                    if ed.convert_from.is_some() {
                        ui.label(RichText::new("Convert to task").size(13.0).color(pal.dim));
                    } else if ed.key.is_none() {
                        // Google Calendar's "Event | Task" switch
                        for (task, label) in [(false, "Event"), (true, "Task")] {
                            let sel = ed.task == task;
                            let b = Button::new(RichText::new(label).color(if sel { pal.on_accent } else { pal.text }))
                                .fill(if sel { pal.accent } else { Color32::TRANSPARENT })
                                .stroke(Stroke::new(1.0, pal.line))
                                .corner_radius(CornerRadius::same(14))
                                .min_size(vec2(64.0, 28.0));
                            if ui.add(b).clicked() && !sel {
                                ed.task = task;
                                if task {
                                    // tasks are added for the day (time optional), like Google Calendar
                                    ed.ed = ed.sd;
                                }
                            }
                        }
                    } else {
                        let what = if ed.task { "Edit task" } else { "Edit event" };
                        ui.label(RichText::new(what).size(13.0).color(pal.dim));
                    }
                });
                let title = crate::bidi::text_edit(ui, &mut ed.title, theme::font(22.0), false, "title", |t| {
                    t.hint_text("Add title").desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8))
                });
                if ed.first_frame {
                    title.request_focus();
                    ed.first_frame = false;
                }
                if title.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    save = true;
                }
                ui.add_space(6.0);
                let body_h = (screen.height() - 260.0).clamp(220.0, 640.0);
                let left_w = if wide { w - 300.0 } else { w };
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(left_w);
                        egui::ScrollArea::vertical().id_salt("ed_left").max_height(body_h).auto_shrink([false, true]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 9.0;
                            if ed.task {
                                self.task_main(ui, &mut ed, h24, monday);
                                return;
                            }
                            self.editor_main(ui, &mut ed, &writable, h24, monday);
                            if !wide {
                                ui.separator();
                                self.editor_guests(ui, &mut ed);
                            }
                        });
                    });
                    if wide {
                        ui.add_space(14.0);
                        let (r, _) = ui.allocate_exact_size(vec2(1.0, body_h), Sense::hover());
                        ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, pal.line));
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.set_width(270.0);
                            egui::ScrollArea::vertical().id_salt("ed_right").max_height(body_h).auto_shrink([false, true]).show(ui, |ui| {
                                self.editor_guests(ui, &mut ed);
                            });
                        });
                    }
                });
                if let Some(e) = &ed.error {
                    ui.label(RichText::new(e).color(pal.danger));
                }
                ui.add_space(4.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 38.0), Layout::right_to_left(Align::Center), |ui| {
                    let b = Button::new(RichText::new("Save").color(pal.on_accent))
                        .fill(pal.accent)
                        .corner_radius(CornerRadius::same(18))
                        .min_size(vec2(88.0, 36.0));
                    if ui.add(b).on_hover_text("Ctrl+Enter").clicked() {
                        save = true;
                    }
                    let c = Button::new("Cancel").frame(false).min_size(vec2(80.0, 36.0));
                    if ui.add(c).clicked() {
                        keep = false;
                    }
                    if !ed.guests.is_empty() && !ed.task {
                        ui.label(RichText::new("Guests will get an email about changes").size(12.0).color(pal.dim));
                    }
                });
            });

        // Clicking outside always closes it; changes can be brought back with Undo.
        crate::anim::pop(ctx, "editor", resp.response.layer_id, resp.response.rect, 10.0);
        if resp.backdrop_response.clicked() && resp.is_top_modal && !resp.any_popup_open {
            if ed.picker != 0 {
                ed.picker = 0;
            } else {
                keep = false;
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if ed.picker != 0 {
                ed.picker = 0;
            } else {
                keep = false;
            }
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::Enter)) {
            save = true;
        }
        if save {
            self.forget_undo(); // saving may offer its own
            keep = !self.save_editor(&mut ed);
        }
        if keep {
            self.editor = Some(ed);
        } else if !save {
            self.discard_editor(ed, None);
        }
    }

    /// The editor (or the quick-create card, at `card`) was closed without saving: offers Undo if
    /// something was typed or changed.
    pub fn discard_editor(&mut self, ed: Editor, card: Option<egui::Rect>) {
        if ed.has_changes() {
            let msg = match (ed.key.is_some(), ed.task) {
                (true, _) => "Changes not saved",
                (false, true) => "Task not saved",
                (false, false) => "Event not saved",
            };
            self.notify_undo(msg, crate::app::Undo::Discard(Box::new(ed), card));
        }
    }

    /// Undo of closing the editor: opens it again as it was.
    pub fn reopen_editor(&mut self, mut ed: Editor, card: Option<egui::Rect>) {
        self.popup = None;
        ed.first_frame = true;
        ed.uploading = 0; // an upload that was running had nowhere to go
        let open = self.editor.take().map(|e| (e, None)).or(self.quick.take().map(|q| (q.ed, Some(q.anchor))));
        match card {
            Some(anchor) => self.quick = Some(crate::quick::Quick { ed, anchor, opened: self.frame_nr, reveal: false }),
            None => self.editor = Some(ed),
        }
        if let Some((e, card)) = open {
            self.discard_editor(e, card);
        }
    }

    fn editor_main(&mut self, ui: &mut egui::Ui, ed: &mut Editor, writable: &[Calendar], h24: bool, monday: bool) {
        let pal = self.pal;
        let ic = |ui: &mut egui::Ui, s: &str| {
            ui.add_sized([24.0, 22.0], egui::Label::new(RichText::new(s).size(16.0).color(pal.dim)));
        };

        // ---- when
        ui.horizontal_wrapped(|ui| {
            ic(ui, icon::CLOCK);
            if ui.selectable_label(ed.picker == 1, ed.sd.format("%a, %b %-d, %Y").to_string()).clicked() {
                ed.picker = if ed.picker == 1 { 0 } else { 1 };
                ed.picker_month = month_start(ym_of(ed.sd));
            }
            if !ed.all_day {
                let before = ed.sm;
                time_combo(ui, "start_t", &mut ed.sm, None, h24);
                if before != ed.sm && ed.sd == ed.ed {
                    let dur = ed.em as i64 - before as i64;
                    let ne = ed.sm as i64 + dur.max(15);
                    if ne < 24 * 60 {
                        ed.em = ne as u32;
                    } else {
                        ed.ed = ed.sd + Duration::days(1);
                        ed.em = (ne - 24 * 60) as u32;
                    }
                }
                ui.label("–");
                let base = if ed.sd == ed.ed { Some(ed.sm) } else { None };
                time_combo(ui, "end_t", &mut ed.em, base, h24);
            } else {
                ui.label("–");
            }
            if ed.all_day || ed.ed != ed.sd {
                if ui.selectable_label(ed.picker == 2, ed.ed.format("%a, %b %-d, %Y").to_string()).clicked() {
                    ed.picker = if ed.picker == 2 { 0 } else { 2 };
                    ed.picker_month = month_start(ym_of(ed.ed));
                }
            } else if ui.small_button("+ end date").on_hover_text("Make this event span days").clicked() {
                ed.picker = 2;
                ed.picker_month = month_start(ym_of(ed.ed));
            }
        });
        if ed.picker == 1 || ed.picker == 2 {
            ui.horizontal(|ui| {
                ui.add_space(30.0);
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    let sel = if ed.picker == 1 { ed.sd } else { ed.ed };
                    if let Some(d) = views::mini_month(ui, "editor", &mut ed.picker_month, sel, self.today, monday, pal, None, true, None) {
                        if ed.picker == 1 {
                            let delta = d - ed.sd;
                            ed.sd = d;
                            ed.ed += delta;
                        } else {
                            ed.ed = d;
                        }
                        ed.picker = 0;
                    }
                });
            });
        }

        // ---- all day + repeat
        ui.horizontal(|ui| {
            ui.add_space(30.0);
            if crate::theme::check(ui, &mut ed.all_day, "All day").changed() {
                ed.transparent = ed.all_day && ed.orig.is_none();
            }
            ui.add_space(10.0);
            if ed.rule_loading {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(RichText::new("Loading repeat…").color(pal.dim));
            } else {
                self.repeat_combo(ui, ed);
            }
        });
        if ed.custom && ed.rule.is_some() {
            self.custom_rule(ui, ed, monday);
        }
        if ed.orig.as_ref().is_some_and(|o| o.recurring()) && !ed.rule_loading {
            ui.horizontal(|ui| {
                ui.add_space(30.0);
                ui.label(RichText::new("Recurring event: you'll choose which occurrences to change when you save.").size(12.0).color(pal.dim));
            });
        }

        // ---- conferencing
        ui.horizontal(|ui| {
            ic(ui, icon::VIDEO);
            if let (Some(m), false) = (&ed.meet, ed.remove_meet) {
                let b = Button::new(RichText::new("Join with Google Meet").color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16));
                if ui.add(b).on_hover_text(m.as_str()).clicked() {
                    let _ = crate::model::open_web(m);
                }
                if ui.small_button("Remove").on_hover_text("Remove the Meet link").clicked() {
                    ed.remove_meet = true;
                }
            } else if ed.add_meet {
                ui.label(RichText::new("A Google Meet link will be added").color(pal.text));
                if ui.small_button(icon::CLOSE).on_hover_text("Don't add").clicked() {
                    ed.add_meet = false;
                }
            } else {
                let b = Button::new("Add Google Meet video conferencing").corner_radius(CornerRadius::same(16));
                if ui.add(b).clicked() {
                    ed.add_meet = true;
                    ed.remove_meet = false;
                }
            }
        });

        // ---- location
        ui.horizontal(|ui| {
            ic(ui, icon::PIN);
            crate::bidi::text_edit(ui, &mut ed.location, theme::font(14.0), false, "location", |t| t.hint_text("Add location").desired_width(f32::INFINITY));
        });

        // ---- notifications
        ui.horizontal_top(|ui| {
            ic(ui, icon::BELL);
            ui.vertical(|ui| {
                let cal_defaults = self.cal(&ed.cal_id).map(|c| c.default_reminders.clone()).unwrap_or_default();
                if ed.use_default_rem {
                    let desc = if ed.all_day || cal_defaults.is_empty() {
                        "Default notifications (none)".to_string()
                    } else {
                        let v: Vec<String> = cal_defaults.iter().map(describe_reminder).collect();
                        format!("Default: {}", v.join(", "))
                    };
                    ui.horizontal(|ui| {
                        ui.label(desc);
                        if ui.small_button("Customize").clicked() {
                            ed.use_default_rem = false;
                            ed.reminders = if ed.all_day { vec![] } else { cal_defaults.clone() };
                        }
                    });
                } else {
                    let mut remove = None;
                    for (i, r) in ed.reminders.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ComboBox::from_id_salt(("rem_m", i))
                                .selected_text(if r.method == "email" { "Email" } else { "Notification" })
                                .width(110.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut r.method, "popup".to_string(), "Notification");
                                    ui.selectable_value(&mut r.method, "email".to_string(), "Email");
                                });
                            let (mut n, mut u) = split_minutes(r.minutes);
                            let before = (n, u);
                            ui.add(egui::DragValue::new(&mut n).range(0..=40320 / u.max(1)).speed(0.2));
                            ComboBox::from_id_salt(("rem_u", i))
                                .selected_text(UNITS.iter().find(|x| x.0 == u).map(|x| x.1).unwrap_or("minutes"))
                                .width(90.0)
                                .show_ui(ui, |ui| {
                                    for (val, name) in UNITS.iter().rev() {
                                        ui.selectable_value(&mut u, *val, *name);
                                    }
                                });
                            if (n, u) != before {
                                r.minutes = (n * u).clamp(0, 40320);
                            }
                            ui.label("before");
                            if ui.small_button(icon::CLOSE).on_hover_text("Remove notification").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove {
                        ed.reminders.remove(i);
                    }
                    ui.horizontal(|ui| {
                        if ed.reminders.len() < 5 && ui.small_button("Add notification").clicked() {
                            ed.reminders.push(Reminder { method: "popup".into(), minutes: if ed.all_day { 1440 } else { 10 } });
                        }
                        if ui.small_button("Use default").clicked() {
                            ed.use_default_rem = true;
                        }
                    });
                }
            });
        });

        // ---- calendar + color
        ui.horizontal(|ui| {
            ic(ui, icon::CALENDAR);
            let cur = writable.iter().find(|c| c.id == ed.cal_id);
            let cur_name = cur.map(|c| c.name.clone()).unwrap_or_default();
            ComboBox::from_id_salt("cal").selected_text(cur_name).width(220.0).show_ui(ui, |ui| {
                for c in writable {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 6.0, rgb(c.color));
                        ui.selectable_value(&mut ed.cal_id, c.id.clone(), &c.name);
                    });
                }
            });
            let cal_color = cur.map(|c| rgb(c.color)).unwrap_or(pal.accent);
            let shown = ed.color_id.as_deref().and_then(event_color).unwrap_or(cal_color);
            let labels = self.settings.labels.clone();
            let name = ed
                .color_id
                .as_deref()
                .and_then(|id| labels.iter().find(|l| l.color == id).map(|l| l.name.as_str()).or_else(|| EVENT_COLORS.iter().find(|c| c.0 == id).map(|c| c.1)))
                .unwrap_or("Calendar color")
                .to_string();
            ui.add_space(6.0);
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 7.0, shown);
            ComboBox::from_id_salt("color").selected_text(name).width(140.0).show_ui(ui, |ui| {
                let mut pick = |ui: &mut egui::Ui, id: Option<String>, label: &str, col: Color32| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 6.0, col);
                        ui.selectable_value(&mut ed.color_id, id, label);
                    });
                };
                pick(ui, None, "Calendar color", cal_color);
                for l in &labels {
                    pick(ui, Some(l.color.clone()), &l.name, event_color(&l.color).unwrap_or(cal_color));
                }
                if !labels.is_empty() {
                    ui.separator();
                }
                for (id, label, c) in EVENT_COLORS {
                    pick(ui, Some(id.to_string()), label, rgb(c));
                }
            });
        });

        // ---- busy / visibility
        ui.horizontal(|ui| {
            ic(ui, icon::BAG);
            ComboBox::from_id_salt("busy")
                .selected_text(if ed.transparent { "Free" } else { "Busy" })
                .width(80.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut ed.transparent, false, "Busy");
                    ui.selectable_value(&mut ed.transparent, true, "Free");
                });
            ui.add_space(8.0);
            ui.label(RichText::new(icon::LOCK).size(14.0).color(pal.dim));
            let vis_label = |v: &str| match v {
                "public" => "Public",
                "private" => "Private",
                _ => "Default visibility",
            };
            ComboBox::from_id_salt("vis").selected_text(vis_label(&ed.visibility)).width(150.0).show_ui(ui, |ui| {
                for v in ["default", "public", "private"] {
                    ui.selectable_value(&mut ed.visibility, v.to_string(), vis_label(v));
                }
            });
        });

        // ---- description
        ui.horizontal_top(|ui| {
            ic(ui, icon::TEXT);
            crate::bidi::text_edit(ui, &mut ed.description, theme::font(14.0), true, "description", |t| {
                t.hint_text("Add description").desired_rows(5).desired_width(f32::INFINITY)
            });
        });

        // ---- attachments
        self.attachments_ui(ui, ed);
    }

    pub fn repeat_combo(&self, ui: &mut egui::Ui, ed: &mut Editor) {
        let presets = recur::presets(ed.sd);
        let label = match &ed.rule {
            None => "Does not repeat".to_string(),
            Some(r) => r.describe(ed.sd),
        };
        ComboBox::from_id_salt("repeat").selected_text(label).width(290.0).height(320.0).show_ui(ui, |ui| {
            if ui.selectable_label(ed.rule.is_none(), "Does not repeat").clicked() {
                ed.rule = None;
                ed.custom = false;
            }
            for p in presets {
                let sel = ed.rule.as_ref() == Some(&p) && !ed.custom;
                if ui.selectable_label(sel, p.describe(ed.sd)).clicked() {
                    ed.rule = Some(p);
                    ed.custom = false;
                }
            }
            if ui.selectable_label(ed.custom, "Custom…").clicked() {
                ed.custom = true;
                if ed.rule.is_none() {
                    let mut r = Rule::new(Freq::Weekly);
                    r.byday = vec![(0, ed.sd.weekday())];
                    ed.rule = Some(r);
                }
            }
        });
    }

    pub fn custom_rule(&self, ui: &mut egui::Ui, ed: &mut Editor, monday: bool) {
        let pal = self.pal;
        let sd = ed.sd;
        let mut open_picker = false;
        Frame::new()
            .fill(pal.side)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                let Some(r) = ed.rule.as_mut() else { return };
                ui.horizontal(|ui| {
                    ui.label("Repeat every");
                    ui.add(egui::DragValue::new(&mut r.interval).range(1..=99).speed(0.1));
                    let plural = r.interval != 1;
                    let name = |f: Freq| {
                        let s = match f {
                            Freq::Daily => "day",
                            Freq::Weekly => "week",
                            Freq::Monthly => "month",
                            Freq::Yearly => "year",
                        };
                        if plural { format!("{s}s") } else { s.to_string() }
                    };
                    let before = r.freq;
                    ComboBox::from_id_salt("freq").selected_text(name(r.freq)).width(90.0).show_ui(ui, |ui| {
                        for f in [Freq::Daily, Freq::Weekly, Freq::Monthly, Freq::Yearly] {
                            ui.selectable_value(&mut r.freq, f, name(f));
                        }
                    });
                    if before != r.freq {
                        r.byday.clear();
                        r.bymonthday = None;
                        match r.freq {
                            Freq::Weekly => r.byday = vec![(0, sd.weekday())],
                            Freq::Monthly => r.bymonthday = Some(sd.day() as i32),
                            _ => {}
                        }
                    }
                });
                if r.freq == Freq::Weekly {
                    ui.horizontal(|ui| {
                        ui.label("Repeat on");
                        let mut days = recur::WEEKDAYS.to_vec();
                        if monday {
                            days.rotate_left(1);
                        }
                        for w in days {
                            let on = r.byday.iter().any(|x| x.1 == w);
                            let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
                            let p = ui.painter();
                            p.circle_filled(rect.center(), 13.0, if on { pal.accent } else { pal.hover });
                            let letter: String = recur::wd_name(w).chars().take(1).collect();
                            p.text(rect.center(), egui::Align2::CENTER_CENTER, letter, bold(11.5), if on { pal.on_accent } else { pal.text });
                            if resp.on_hover_text(recur::wd_name(w)).clicked() {
                                if on {
                                    r.byday.retain(|x| x.1 != w);
                                } else {
                                    r.byday.push((0, w));
                                    r.byday.sort_by_key(|x| x.1.num_days_from_sunday());
                                }
                            }
                        }
                    });
                }
                if r.freq == Freq::Monthly {
                    let mut opts = vec![(format!("Monthly on day {}", sd.day()), None, Some(sd.day() as i32))];
                    let n = recur::nth_in_month(sd).min(4);
                    let wd = sd.weekday();
                    let ord = ["", "first", "second", "third", "fourth"][n as usize];
                    opts.push((format!("Monthly on the {ord} {}", recur::wd_name(wd)), Some((n, wd)), None));
                    if recur::is_last_in_month(sd) {
                        opts.push((format!("Monthly on the last {}", recur::wd_name(wd)), Some((-1, wd)), None));
                    }
                    let cur = opts
                        .iter()
                        .position(|o| (o.1.is_some() && r.byday.first().copied() == o.1) || (o.2.is_some() && r.bymonthday == o.2))
                        .unwrap_or(0);
                    let mut pick = cur;
                    ComboBox::from_id_salt("mmode").selected_text(opts[cur].0.clone()).width(260.0).show_ui(ui, |ui| {
                        for (i, o) in opts.iter().enumerate() {
                            ui.selectable_value(&mut pick, i, &o.0);
                        }
                    });
                    if pick != cur || (r.byday.is_empty() && r.bymonthday.is_none()) {
                        let o = &opts[pick];
                        r.byday = o.1.into_iter().collect();
                        r.bymonthday = o.2;
                    }
                }
                ui.add_space(4.0);
                ui.label("Ends");
                let mode = match r.end {
                    End::Never => 0,
                    End::Until(_) => 1,
                    End::Count(_) => 2,
                };
                ui.horizontal(|ui| {
                    if crate::theme::radio(ui, mode == 0, "Never").clicked() {
                        r.end = End::Never;
                    }
                });
                ui.horizontal(|ui| {
                    if crate::theme::radio(ui, mode == 1, "On").clicked() && mode != 1 {
                        r.end = End::Until(add_months(sd, 3));
                    }
                    if let End::Until(d) = r.end {
                        if ui.selectable_label(ed.picker == 3, d.format("%b %-d, %Y").to_string()).clicked() {
                            open_picker = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if crate::theme::radio(ui, mode == 2, "After").clicked() && mode != 2 {
                        r.end = End::Count(13);
                    }
                    if let End::Count(n) = &mut r.end {
                        ui.add(egui::DragValue::new(n).range(1..=730).speed(0.2));
                        ui.label("occurrences");
                    }
                });
            });
        if open_picker {
            if let Some(End::Until(d)) = ed.rule.as_ref().map(|r| r.end.clone()) {
                ed.picker = if ed.picker == 3 { 0 } else { 3 };
                ed.picker_month = month_start(ym_of(d));
            }
        }
        if ed.picker == 3 {
            if let Some(End::Until(d)) = ed.rule.as_ref().map(|r| r.end.clone()) {
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    ui.vertical(|ui| {
                        ui.set_width(220.0);
                        if let Some(nd) = views::mini_month(ui, "until", &mut ed.picker_month, d, self.today, monday, pal, None, true, None) {
                            if let Some(r) = ed.rule.as_mut() {
                                r.end = End::Until(nd.max(sd));
                            }
                            ed.picker = 0;
                        }
                    });
                });
            }
        }
    }

    fn editor_guests(&mut self, ui: &mut egui::Ui, ed: &mut Editor) {
        let pal = self.pal;
        ui.label(RichText::new("Guests").font(bold(14.0)));
        ui.add_space(4.0);
        let mut add = false;
        ui.horizontal(|ui| {
            let r = ui.add(TextEdit::singleline(&mut ed.guest_input).hint_text("Add guests (email)").desired_width(ui.available_width() - 50.0));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                add = true;
                r.request_focus();
            }
            if ui.button("Add").clicked() {
                add = true;
            }
        });
        if add {
            for part in ed.guest_input.split([',', ';', ' ']) {
                let email = part.trim().trim_matches(['<', '>']);
                if email.contains('@') && !ed.guests.iter().any(|g| g.email.eq_ignore_ascii_case(email)) {
                    ed.guests.push(Attendee { email: email.to_string(), status: "needsAction".into(), ..Default::default() });
                }
            }
            ed.guest_input.clear();
        }
        ui.add_space(4.0);
        if ed.guests.is_empty() {
            ui.label(RichText::new("No guests").color(pal.dim).size(12.5));
        } else {
            let yes = ed.guests.iter().filter(|g| g.status == "accepted").count();
            let awaiting = ed.guests.iter().filter(|g| g.status == "needsAction").count();
            ui.label(RichText::new(format!("{} guests · {yes} yes · {awaiting} awaiting", ed.guests.len())).size(12.0).color(pal.dim));
        }
        let mut remove = None;
        for (i, g) in ed.guests.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let (mark, c) = match g.status.as_str() {
                    "accepted" => (icon::CHECK, Color32::from_rgb(0x1e, 0x8e, 0x3e)),
                    "declined" => (icon::CLOSE, pal.danger),
                    "tentative" => (icon::HELP, pal.dim),
                    _ => ("", pal.dim),
                };
                ui.add_sized([14.0, 18.0], egui::Label::new(RichText::new(mark).size(10.0).color(c)));
                let mut name = g.name.clone().unwrap_or_else(|| g.email.clone());
                if g.organizer {
                    name.push_str(" · Organizer");
                }
                if g.optional {
                    name.push_str(" · Optional");
                }
                ui.add(egui::Label::new(RichText::new(name).size(13.0)).truncate()).on_hover_text(&g.email);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !g.organizer && ui.small_button(icon::CLOSE).on_hover_text("Remove").clicked() {
                        remove = Some(i);
                    }
                    if !g.organizer && !g.is_self {
                        let tip = if g.optional { "Mark as required" } else { "Mark as optional" };
                        if ui.small_button(icon::PEOPLE).on_hover_text(tip).clicked() {
                            g.optional = !g.optional;
                        }
                    }
                });
            });
        }
        if let Some(i) = remove {
            ed.guests.remove(i);
        }
        if ed.guests.is_empty() {
            return; // nothing to set permissions for
        }
        ui.add_space(10.0);
        ui.label(RichText::new("Guest permissions").font(bold(13.0)));
        crate::theme::check(ui, &mut ed.guests_can_modify, "Modify event");
        crate::theme::check(ui, &mut ed.guests_can_invite, "Invite others");
        crate::theme::check(ui, &mut ed.guests_can_see, "See guest list");
    }
}

/// Reads the repeat rule of a series master into the editor.
pub fn fill_rule(ed: &mut Editor, master: &Value) {
    let lines = master_lines(master);
    let rule = lines.iter().find(|l| l.starts_with("RRULE:")).and_then(|l| Rule::parse(l));
    ed.other_rec = lines.into_iter().filter(|l| !l.starts_with("RRULE:")).collect();
    ed.custom = rule.as_ref().is_some_and(|r| !recur::presets(ed.sd).contains(r));
    ed.orig_rule = rule.clone();
    ed.rule = rule;
    ed.rule_loading = false;
}

/// The repeat of a series, for a task made from it (starting at the converted occurrence).
/// A "N times" end counts from the series' first date, so it becomes the series' last date.
pub fn task_rule(master: &Value) -> Option<Rule> {
    let mut r = master_lines(master).iter().find(|l| l.starts_with("RRULE:")).and_then(|l| Rule::parse(l))?;
    let first = master["start"]["date"].as_str().or_else(|| master["start"]["dateTime"].as_str()).and_then(|s| NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok());
    if let (End::Count(_), Some(first)) = (&r.end, first) {
        if let Some(last) = r.occurrences(first, first, first + Duration::days(366 * 30)).last().copied() {
            r.end = End::Until(last);
        }
    }
    Some(r)
}

/// The days a series skips (`EXDATE` lines), as local dates.
pub fn skipped_days(master: &Value) -> Vec<NaiveDate> {
    let mut out = vec![];
    for l in master_lines(master).iter().filter(|l| l.starts_with("EXDATE")) {
        let Some((_, vals)) = l.split_once(':') else { continue };
        for v in vals.split(',') {
            let v = v.trim();
            let d = if let Some(utc) = v.strip_suffix('Z') {
                chrono::NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok().map(|t| Utc.from_utc_datetime(&t).with_timezone(&Local).date_naive())
            } else {
                v.get(..8).and_then(|s| NaiveDate::parse_from_str(s, "%Y%m%d").ok())
            };
            out.extend(d);
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn fill_rule_for_task(ed: &mut Editor, master: &Value) {
    ed.task_skip = skipped_days(master);
    ed.rule = task_rule(master);
    ed.orig_rule = None;
    ed.other_rec.clear();
    ed.custom = ed.rule.as_ref().is_some_and(|r| !recur::presets(ed.sd).contains(r));
    ed.rule_loading = false;
}

pub fn strip_nulls(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
        for (_, x) in o.iter_mut() {
            if let Some(inner) = x.as_object_mut() {
                inner.retain(|_, y| !y.is_null());
            }
        }
    }
    v
}


#[cfg(test)]
mod convert_tests {
    use super::*;

    #[test]
    fn task_from_series_keeps_the_end() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        // weekly on Wednesdays, 4 times from Dec 2: Dec 2, 9, 16, 23
        let master = json!({ "start": { "dateTime": "2026-12-02T09:00:00+02:00" }, "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=WE;COUNT=4", "EXDATE:20261216T070000Z"] });
        let r = task_rule(&master).unwrap();
        assert_eq!(r.end, End::Until(d(12, 23)));
        // converted at Dec 9: the task repeats Dec 9, 16, 23 and then stops
        assert_eq!(r.occurrences(d(12, 9), d(12, 1), d(12, 31)), vec![d(12, 9), d(12, 16), d(12, 23)]);
        // a rule from Google with a UTC end time comes back as a plain date for the task
        let master = json!({ "start": { "date": "2026-12-01" }, "recurrence": ["RRULE:FREQ=DAILY;UNTIL=20261210T215959Z"] });
        assert!(task_rule(&master).unwrap().to_rrule(true).contains("UNTIL=20261210"));
        assert!(task_rule(&json!({ "recurrence": [] })).is_none());
        // skipped days, in the formats Google uses
        let master = json!({ "recurrence": ["RRULE:FREQ=DAILY", "EXDATE;TZID=Asia/Jerusalem:20261216T093000,20261218T093000", "EXDATE;VALUE=DATE:20261220"] });
        assert_eq!(skipped_days(&master), vec![d(12, 16), d(12, 18), d(12, 20)]);
    }
}
