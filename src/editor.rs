//! The full event editor (create / edit / duplicate), modelled on Google Calendar's
//! "More options" page: time, repeat (with custom rules), Meet, location, notifications,
//! busy/free, visibility, calendar and color, description, and guests with permissions.

use crate::api;
use crate::app::{ANY_SCOPE, App, Msg, Scope, ScopeDialog};
use crate::bidi;
use crate::edits::{self, Change, Edit, Times};
use crate::html;
use crate::inputs::time_box;
use crate::model::*;
use crate::planui::{Steps, stepper};
use crate::recur::{self, End, Freq, Rule};
use crate::remind::{self, Notify};
use crate::tasks::Task;
use crate::theme::{self, bold, icon};
use crate::views;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate};
use egui::{self, Align, Button, Color32, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, RichText, Sense, Stroke, vec2};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone)]
pub struct Editor {
    /// This very editor (a file that's being uploaded has to find it again).
    pub uid: u64,
    pub key: Option<EvKey>,
    /// The event as it was when the editor opened (None for new events).
    pub orig: Option<Event>,
    pub cal_id: String,
    pub title: String,
    pub location: String,
    pub description: String,
    /// The description it began with, the way Google has it (with its formatting).
    pub html: String,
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
    /// The day it was on when it was opened, if its repeat goes along to another one.
    pub on: Option<NaiveDate>,
    /// Non-RRULE recurrence lines of the series (EXDATE, RDATE) kept as-is.
    pub other_rec: Vec<String>,
    /// Waiting for this series, to know how it repeats.
    pub rule_loading: Option<EvKey>,
    /// It repeats, but we couldn't find out how.
    pub rule_unknown: bool,
    pub custom: bool,
    // notifications, and what they were when the editor opened
    pub notify: Notify,
    pub notify_was: Notify,
    /// What it had with a time, while it's all-day (or the other way round).
    notify_other: Option<Notify>,
    // guests
    pub guests: Vec<Attendee>,
    pub guest_input: String,
    pub guest_error: Option<String>,
    /// People from other events (address, name), those you meet most first.
    pub contacts: Option<Vec<(String, String)>>,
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
    /// Files on their way to Google Drive, one after the other.
    pub uploads: std::collections::VecDeque<std::path::PathBuf>,
    /// ...as soon as someone is signed in again.
    pub uploads_wait: bool,
    /// The file dialog is open.
    pub picking: bool,
    pub want_attach: bool,
    // task mode
    pub task: bool,
    pub task_list: String,
    /// The task as it was when the editor opened (None for a new one).
    pub task_was: Option<Task>,
    /// A task without a date.
    pub undated: bool,
    /// Editing a Google task: take it out of Google Tasks until its date and time.
    pub task_hide: bool,
    /// "Convert to task": the event this task is made from.
    pub convert_from: Option<Event>,
    /// Remove that event once the task is saved.
    pub convert_remove: bool,
    /// Days the converted series skipped (its EXDATEs): the task skips them too.
    pub task_skip: Vec<NaiveDate>,
    /// It's a birthday (see `birthdays.rs`), and what's typed to choose its day.
    pub birthday: bool,
    pub typed_day: String,
    /// The content when the editor opened (`content()`), to tell whether anything was changed.
    pub opened_as: String,
}

impl Editor {
    /// What's edited here.
    pub fn what(&self) -> &'static str {
        match (self.task, self.birthday) {
            (true, _) => "task",
            (_, true) => "birthday",
            _ => "event",
        }
    }

    /// Everything that can be edited, except the repeat rule (it may load after opening).
    fn content(&self) -> String {
        format!(
            "{:?}",
            (
                (&self.title, &self.location, &self.description, &self.guest_input, &self.cal_id, &self.task_list),
                (self.all_day, self.sd, self.sm, self.ed, self.em, &self.color_id),
                (self.task, self.task_hide, self.undated),
                (&self.notify, &self.guests, &self.attachments),
                (self.guests_can_modify, self.guests_can_invite, self.guests_can_see),
                (self.add_meet, self.remove_meet, self.transparent, &self.visibility, self.convert_remove),
            )
        )
    }

    /// How it repeated at first, on the day it is now: what was "weekly on Monday" goes along to
    /// Tuesday.
    pub fn usual_rule(&self) -> Option<Rule> {
        let r = self.orig_rule.as_ref()?;
        let from = self.on.filter(|d| *d != self.sd);
        Some(from.and_then(|d| recur::moved(r, d, d, self.sd)).map_or_else(|| r.clone(), |m| m.rule))
    }

    /// To another day, with how it repeats.
    pub fn set_day(&mut self, d: NaiveDate) {
        let same = self.on.is_some() && self.rule == self.usual_rule();
        let was = std::mem::replace(&mut self.sd, d);
        self.ed += d - was;
        self.undated = false;
        if matches!(self.task_was, Some(Task::Google { .. })) {
            return; // (that repeats in Google Tasks, the way it does there)
        }
        if same {
            self.rule = self.usual_rule();
            return;
        }
        let Some(r) = &mut self.rule else { return };
        // (the day it ends on was chosen; that one stays)
        let end = match r.end {
            End::Until(u) if u < d => End::Until(add_months(d, 3)),
            ref e => e.clone(),
        };
        if let Some(m) = recur::moved(r, was, was, d) {
            *r = m.rule;
        }
        r.end = end;
    }

    /// It repeats in a way that's not in the list.
    pub fn is_custom(&self) -> bool {
        self.rule.as_ref().is_some_and(|r| !recur::presets(self.sd).contains(r))
    }

    /// Minutes from the start to the end.
    fn length(&self) -> i64 {
        (self.ed - self.sd).num_days() * 1440 + self.em as i64 - self.sm as i64
    }

    fn set_length(&mut self, minutes: i64) {
        let end = self.sm as i64 + minutes;
        self.ed = self.sd + Duration::days(end.div_euclid(1440));
        self.em = end.rem_euclid(1440) as u32;
    }

    /// Another start time. It takes as long as before.
    pub fn set_start(&mut self, minute: u32) {
        let len = self.length();
        self.sm = minute;
        self.set_length(if len < 0 { 60 } else { len });
    }

    /// Another end time: the first one after the start, unless it's longer than a day anyway.
    pub fn set_end(&mut self, minute: u32) {
        if self.length() < 1440 {
            self.set_length((minute as i64 - self.sm as i64).rem_euclid(1440));
        } else {
            self.em = minute;
        }
    }

    /// `usual`: how long a new event takes, `now`: the minute of the day if it's today.
    pub fn set_all_day(&mut self, on: bool, usual: i64, now: Option<u32>) {
        if self.all_day != on {
            // ("10 minutes before" means something else for a whole day: the calendar's default
            // ones take over, and what was chosen comes back with the time)
            let was = std::mem::take(&mut self.notify);
            let new = Notify { default: was != Notify::default(), ..Default::default() };
            self.notify = self.notify_other.replace(was).unwrap_or(new);
        }
        self.all_day = on;
        if self.orig.is_none() {
            self.transparent = on;
        }
        if on {
            // (one that ends at midnight isn't on the next day)
            if self.em == 0 && self.ed > self.sd {
                self.ed -= Duration::days(1);
            }
        } else if self.sm == 0 && self.em == 0 {
            let days = self.ed - self.sd;
            self.sm = now.map_or(9 * 60, |m| (m / 60 + 1).min(23) * 60);
            self.set_length(usual);
            self.ed += days;
        } else if self.length() <= 0 {
            self.ed = self.sd + Duration::days(1);
        }
    }

    /// It's someone else's event, and only they can change it for everyone.
    fn guest_only(&self) -> bool {
        self.orig.as_ref().is_some_and(|o| !o.self_organizer && !o.guests_can_modify && !o.attendees.is_empty())
    }

    /// Adds the guests that were typed. False if some of it isn't an address (that stays there).
    pub fn add_guests(&mut self) -> bool {
        let mut left = vec![];
        for part in std::mem::take(&mut self.guest_input).split([',', ';', '\n']).map(str::trim).filter(|p| !p.is_empty()) {
            // "Dan Cohen <dan@example.com>", or just addresses
            let found: Vec<&str> = match part.split_once('<') {
                Some((_, mail)) => vec![mail.trim_end_matches('>').trim()],
                None => part.split_whitespace().collect(),
            };
            if !found.iter().all(|m| is_email(m)) {
                left.push(part.to_string());
                continue;
            }
            for m in found {
                if !self.guests.iter().any(|g| g.email.eq_ignore_ascii_case(m)) {
                    let name = self.contacts.iter().flatten().find(|c| c.0.eq_ignore_ascii_case(m) && !c.1.is_empty()).map(|c| c.1.clone());
                    self.guests.push(Attendee { email: m.to_string(), name, status: "needsAction".into(), ..Default::default() });
                }
            }
        }
        self.guest_error = left.first().map(|l| format!("\"{l}\" isn't an email address."));
        self.guest_input = left.join(", ");
        left.is_empty()
    }

    /// Closing it now would lose something.
    pub fn has_changes(&self) -> bool {
        match self.key {
            None => !self.is_blank(),
            Some(_) => self.rule != self.usual_rule() || self.content() != self.opened_as || !self.uploads.is_empty(),
        }
    }

    /// A new event or task with nothing entered (only the prefilled date, time and calendar).
    pub(crate) fn is_blank(&self) -> bool {
        self.key.is_none()
            && [&self.title, &self.location, &self.description, &self.guest_input].iter().all(|t| t.trim().is_empty())
            && self.guests.is_empty()
            && self.attachments.is_empty()
            && self.uploads.is_empty()
            && !self.add_meet
    }
}

fn is_email(s: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '@' | '<' | '>' | '"' | '(' | ')' | ','));
    s.split_once('@').is_some_and(|(who, at)| ok(who) && ok(at) && at.contains('.') && !at.starts_with('.') && !at.ends_with('.'))
}

/// The next editor's `uid`.
fn next_uid() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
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
            uid: next_uid(),
            key: None,
            orig: None,
            cal_id: cal,
            title: String::new(),
            location: String::new(),
            description: String::new(),
            html: String::new(),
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
            on: None,
            other_rec: vec![],
            rule_loading: None,
            rule_unknown: false,
            custom: false,
            notify: Notify { default: true, ..Default::default() },
            notify_was: Notify { default: true, ..Default::default() },
            notify_other: None,
            guests: vec![],
            guest_input: String::new(),
            guest_error: None,
            contacts: None,
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see: true,
            meet: None,
            add_meet: false,
            remove_meet: false,
            transparent: all_day,
            visibility: "default".into(),
            attachments: vec![],
            uploads: Default::default(),
            uploads_wait: false,
            picking: false,
            want_attach: false,
            task: false,
            task_list: self.default_task_list(),
            task_was: None,
            undated: false,
            task_hide: false,
            convert_from: None,
            convert_remove: false,
            task_skip: vec![],
            birthday: false,
            typed_day: String::new(),
            opened_as: String::new(),
        }
    }

    fn editor_from(&self, ev: &Event) -> Editor {
        let mut e = self.blank_editor(ev.cal_id.clone(), ev.start, ev.end, ev.all_day);
        e.title = ev.title.clone();
        e.location = ev.location.clone();
        e.description = strip_html(&ev.description);
        e.html = ev.description.clone();
        e.ed = if ev.all_day { ev.last_date() } else { ev.end.date_naive() };
        e.color_id = ev.color_id.clone();
        e.notify = Notify::of(ev, self.default_reminders(&ev.cal_id));
        e.notify_was = e.notify.clone();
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
        e.on = Some(ev.start_date());
        e.birthday = ev.birthday();
        if !e.birthday {
            self.load_rule(&mut e, ev);
        } else if let Some(sid) = &ev.recurring_event_id {
            self.fetch_master((ev.cal_id.clone(), sid.clone())); // (to show a change right away)
        }
        self.editor = Some(e);
    }

    /// How a series repeats is in the series itself, which may have to be fetched first.
    pub fn load_rule(&mut self, e: &mut Editor, ev: &Event) {
        let Some(sid) = &ev.recurring_event_id else { return };
        let key = (ev.cal_id.clone(), sid.clone());
        e.rule_loading = Some(key.clone());
        self.fetch_master(key);
        self.rule_arrived(e);
    }

    /// Takes the rule over once it's there.
    fn rule_arrived(&self, e: &mut Editor) {
        let Some(key) = &e.rule_loading else { return };
        if let Some(m) = self.masters.get(key) {
            match (e.task, e.orig.is_some()) {
                (true, _) => fill_rule_for_task(e, m),
                (false, true) => fill_rule(e, m),
                (false, false) => {
                    // a copy: the same from this day on
                    fill_rule(e, m);
                    e.rule = task_rule(m);
                    e.orig_rule = None;
                    e.other_rec.clear();
                }
            }
            e.rule_loading = None;
        } else if !self.master_pending.contains(key) {
            e.rule_loading = None;
            e.rule_unknown = true;
        }
    }

    pub fn open_duplicate(&mut self, ev: &Event) {
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return;
        }
        self.popup = None;
        let mut e = self.editor_from(ev);
        if !self.cal(&ev.cal_id).is_some_and(|c| c.writable) {
            if let Some(c) = self.default_cal() {
                e.cal_id = c;
            }
        }
        // a copy gets its own Meet link and no responses
        e.meet = None;
        e.add_meet = ev.meet.is_some();
        for g in &mut e.guests {
            g.status = "needsAction".into();
        }
        e.guests.retain(|g| !g.is_self);
        self.load_rule(&mut e, ev);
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
        ed.error = None;
        if ed.rule_loading.is_some() {
            ed.error = Some("Still loading the repeat settings…".into());
            return false;
        }
        if ed.rule != ed.usual_rule() {
            ed.rule = ed.rule.take().map(|r| r.with_weeks(self.settings.week_starts_monday));
        }
        match ed.convert_from.clone() {
            _ if ed.birthday => self.save_birthday(ed),
            _ if !ed.task => self.save_event(ed),
            Some(ev) => self.convert(ed, ev),
            None => self.save_task(ed),
        }
    }

    fn save_event(&mut self, ed: &mut Editor) -> bool {
        let (start, end) = Self::editor_times(ed);
        let guests = ed.add_guests();
        ed.error = match &ed.rule {
            _ if !ed.uploads.is_empty() => Some("Wait for the attachment to finish uploading, or stop it.".into()),
            _ if ed.attachments.len() > crate::files::MOST => Some(format!("An event can have {} files at most.", crate::files::MOST)),
            _ if end < start || (ed.all_day && ed.ed < ed.sd) => Some("The event ends before it starts.".into()),
            Some(r) if r.freq == Freq::Weekly && r.byday.is_empty() => Some("Pick at least one day of the week to repeat on.".into()),
            _ if !guests => ed.guest_error.clone(),
            _ => None,
        };
        if ed.error.is_some() {
            return false;
        }

        // What's typed the same way stays exactly what it was.
        let text = |new: &str, old: Option<&String>| old.filter(|o| o.trim() == new.trim()).cloned().unwrap_or_else(|| new.trim().to_string());
        let o = ed.orig.as_ref();
        let (use_default, reminders) = match o {
            Some(o) if ed.notify == ed.notify_was && o.all_day == ed.all_day && o.cal_id == ed.cal_id => (o.use_default_reminders, o.reminders.clone()),
            _ => ed.notify.reminders(self.default_reminders(&ed.cal_id), ed.all_day),
        };
        let mut new = o.cloned().unwrap_or_else(|| Event { id: edits::new_id(), self_organizer: true, ..Default::default() });
        new.title = text(&ed.title, o.map(|o| &o.title));
        new.location = text(&ed.location, o.map(|o| &o.location));
        new.description = html::edit(&ed.html, &ed.description);
        (new.start, new.end, new.all_day) = (start, end, ed.all_day);
        new.cal_id = ed.cal_id.clone();
        new.color_id = ed.color_id.clone();
        (new.use_default_reminders, new.reminders) = (use_default, reminders);
        new.notify_end = ed.notify.end && !ed.all_day;
        new.attendees = ed.guests.clone();
        new.guests_can_modify = ed.guests_can_modify;
        new.guests_can_invite = ed.guests_can_invite;
        new.guests_can_see = ed.guests_can_see;
        new.transparent = ed.transparent;
        new.visibility = ed.visibility.clone();
        new.attachments = ed.attachments.clone();

        let lines = |ed: &Editor| match &ed.rule {
            Some(r) => std::iter::once(r.to_rrule(ed.all_day)).chain(ed.other_rec.iter().cloned()).collect(),
            None => vec![],
        };
        let draft = Some(Box::new(ed.clone()));
        let Some(orig) = ed.orig.clone() else {
            let rule: Vec<String> = lines(ed);
            if !rule.is_empty() {
                let t = edits::on(&Times::of(&new), edits::first_day(&rule, ed.sd));
                (new.start, new.end) = (t.start, t.end);
            }
            let mut body = api::event_body(&new);
            body["id"] = json!(new.id);
            if ed.add_meet {
                body["conferenceData"] = edits::meet_request();
            }
            if !rule.is_empty() {
                let tz = self.cal(&ed.cal_id).and_then(|c| c.time_zone.clone());
                body["start"] = api::strip_null(api::time_json_tz(new.all_day, &new.start, tz.as_deref()));
                body["end"] = api::strip_null(api::time_json_tz(new.all_day, &new.end, tz.as_deref()));
                body["recurrence"] = json!(edits::lines_there(&rule, &Times::of(&new), tz.as_deref()));
            }
            let said = if rule.is_empty() { "Event created" } else { "Repeating event created" };
            self.add_event(new, body, said, draft);
            return true;
        };

        let mut c = Change::between(&orig, &new);
        if ed.add_meet || ed.remove_meet {
            let (new, old) = if ed.add_meet { (edits::meet_request(), Value::Null) } else { (Value::Null, edits::meet_request()) };
            c.body.insert("conferenceData".into(), new);
            c.was.insert("conferenceData".into(), old);
        }
        if ed.rule != ed.usual_rule() {
            c.rule = Some(lines(ed));
        }
        if c.is_empty() {
            return true; // nothing was changed
        }
        if !orig.recurring() {
            self.change_event(orig, &c, "Event saved", draft);
            return true;
        }
        let allow: &'static [Scope] = if c.rule.is_some() { &[Scope::Following, Scope::All] } else { ANY_SCOPE };
        self.scope = Some(ScopeDialog { ev: orig, edit: Edit::Change(Box::new(c)), task: None, allow, choice: allow[0], draft });
        true
    }

    // ------------------------------------------------------------------ UI

    pub fn editor_ui(&mut self, ctx: &egui::Context) {
        let Some(mut ed) = self.editor.take() else { return };
        if ed.opened_as.is_empty() {
            ed.opened_as = ed.content();
        }
        self.rule_arrived(&mut ed);
        // (Esc closes an open list first)
        let list_open = egui::Popup::is_any_open(ctx);
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let monday = self.settings.week_starts_monday;
        let writable: Vec<Calendar> = self.calendars.iter().filter(|c| c.writable).cloned().collect();
        let (mut keep, mut save, mut delete) = (true, false, false);
        let screen = ctx.content_rect();
        let wide = screen.width() > 900.0 && !ed.task && !ed.birthday;
        let w = match ed.what() {
            "task" => 560.0f32.min(screen.width() - 60.0),
            "birthday" => 420.0,
            _ => if wide { 860.0 } else { (screen.width() - 60.0).max(420.0) },
        };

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
                    } else if ed.birthday && ed.key.is_none() {
                        ui.label(RichText::new("New birthday").size(13.0).color(pal.dim));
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
                                ed.error = None;
                                ed.undated = false;
                            }
                        }
                    } else {
                        ui.label(RichText::new(format!("Edit {}", ed.what())).size(13.0).color(pal.dim));
                    }
                });
                let hint = if ed.birthday { "Dana's birthday" } else { "Add title" };
                let title = bidi::text_edit(ui, &mut ed.title, theme::font(22.0), false, "title", |t| {
                    t.hint_text(RichText::new(hint).size(22.0)).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8))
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
                            if ed.birthday {
                                self.birthday_main(ui, &mut ed, monday);
                                return;
                            }
                            self.editor_main(ui, &mut ed, &writable, h24, monday);
                            if !wide {
                                ui.separator();
                                self.editor_guests(ui, &mut ed);
                                ui.add_space(8.0);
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
                    if !ed.task && ed.guests.iter().any(|g| !g.is_self) {
                        let text = if ed.guest_only() { "You're a guest: what you change is only for you" } else { "Guests will get an email about changes" };
                        ui.label(RichText::new(text).size(12.0).color(pal.dim));
                    }
                    if ed.key.is_some() {
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let b = Button::new(RichText::new(format!("{}   Delete", icon::DELETE)).color(pal.dim)).frame(false).min_size(vec2(0.0, 36.0));
                            delete |= ui.add(b).on_hover_text(format!("Delete this {}", ed.what())).clicked();
                        });
                    }
                });
            });

        // Clicking outside always closes it; changes can be brought back with Undo.
        crate::anim::pop(ctx, "editor", resp.response.layer_id, resp.response.rect, 10.0);
        let outside = resp.backdrop_response.clicked() && resp.is_top_modal && !resp.any_popup_open;
        if outside || ctx.input(|i| i.key_pressed(Key::Escape)) && !list_open {
            if ed.picker != 0 && !ed.birthday {
                ed.picker = 0;
            } else {
                keep = false;
            }
        }
        if ctx.input(|i| i.modifiers.command && (i.key_pressed(Key::Enter) || i.key_pressed(Key::S))) {
            save = true;
        }
        if let (true, Some(key)) = (delete, ed.key.clone()) {
            self.request_delete(key);
            if let Some(d) = &mut self.scope {
                d.draft = Some(Box::new(ed)); // (back to it if they don't delete it after all)
            }
            return;
        }
        if save {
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
            let msg = match ed.what() {
                _ if ed.key.is_some() => "Changes not saved",
                "task" => "Task not saved",
                "birthday" => "Birthday not saved",
                _ => "Event not saved",
            };
            self.notify_undo(msg, crate::app::Undo::Discard(Box::new(ed), card));
        }
    }

    /// Undo of closing the editor: opens it again as it was.
    pub fn reopen_editor(&mut self, mut ed: Editor, card: Option<egui::Rect>) {
        (self.popup, self.modal) = (None, None);
        ed.first_frame = true;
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
            ui.add_sized([24.0, 30.0], egui::Label::new(RichText::new(s).size(16.0).color(pal.dim)));
        };

        // ---- when
        ui.horizontal_wrapped(|ui| {
            ic(ui, icon::CLOCK);
            if ui.selectable_label(ed.picker == 1, ed.sd.format("%a, %b %-d, %Y").to_string()).clicked() {
                ed.picker = if ed.picker == 1 { 0 } else { 1 };
                ed.picker_month = month_start(ym_of(ed.sd));
            }
            if !ed.all_day {
                let mut m = ed.sm;
                if time_box(ui, "start_t", &mut m, None, h24) {
                    ed.set_start(m);
                }
                ui.label("–");
                let mut m = ed.em;
                let short = (0..1440).contains(&ed.length());
                if time_box(ui, "end_t", &mut m, short.then_some(ed.sm), h24) {
                    ed.set_end(m);
                }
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
                ui.add_space(32.0);
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    let sel = if ed.picker == 1 { ed.sd } else { ed.ed };
                    if let Some(d) = views::mini_month(ui, "editor", &mut ed.picker_month, sel, self.today, monday, pal, None, true, None) {
                        if ed.picker == 1 {
                            ed.set_day(d);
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
            ui.add_space(32.0);
            let mut on = ed.all_day;
            if crate::theme::check(ui, &mut on, "All day").changed() {
                ed.set_all_day(on, self.new_event_len(), (ed.sd == self.today).then(|| minute_of_day(&right_now())));
            }
            ui.add_space(10.0);
            self.repeat_combo(ui, ed);
        });
        if ed.custom && ed.rule.is_some() {
            self.custom_rule(ui, ed, monday);
        }
        let note = |ui: &mut egui::Ui, text: String| {
            ui.horizontal(|ui| {
                ui.add_space(32.0);
                crate::app::bidi_text(ui, &text, theme::font(12.0), pal.dim, 2);
            });
        };
        if let Some(d) = ed.rule.as_ref().map(|r| r.first_from(ed.sd)).filter(|d| *d != ed.sd) {
            note(ui, format!("The first one is on {}.", d.format("%A, %B %-d")));
        }
        if ed.orig.as_ref().is_some_and(|o| o.recurring()) && ed.rule_loading.is_none() {
            note(ui, "Repeating event: you'll choose which ones to change when you save.".into());
        }
        if let Some(text) = self.same_time(ed) {
            note(ui, text);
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
                if crate::app::small_icon(ui, icon::CLOSE, "Don't add").clicked() {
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
            bidi::text_edit(ui, &mut ed.location, theme::font(14.0), false, "location", |t| t.hint_text("Add location").desired_width(f32::INFINITY));
        });

        // ---- notifications
        ui.horizontal_top(|ui| {
            ic(ui, icon::BELL);
            ui.vertical(|ui| remind::notify_ui(ui, &mut ed.notify, &self.notify_look(&ed.cal_id, ed.all_day, false)));
        });

        // ---- calendar + color
        ui.horizontal(|ui| {
            ic(ui, icon::CALENDAR);
            let cur = writable.iter().find(|c| c.id == ed.cal_id);
            let dot = |ui: &mut egui::Ui, c: Color32| {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 6.0, c);
            };
            dot(ui, cur.map_or(pal.accent, |c| rgb(c.color)));
            let name = cur.map(|c| c.name.clone()).or_else(|| self.cal(&ed.cal_id).map(|c| c.name.clone())).unwrap_or_default();
            // (only who made an event can move it)
            let own = ed.orig.as_ref().is_none_or(|o| o.self_organizer || o.attendees.is_empty());
            let shown = ui.add_enabled_ui(own, |ui| {
                ComboBox::from_id_salt("cal").selected_text(bidi::one_line(ui, &name, 180.0)).width(200.0).show_ui(ui, |ui| {
                    for c in writable {
                        if crate::planui::menu_row(ui, pal, rgb(c.color), &c.name, c.id == ed.cal_id).clicked() {
                            ed.cal_id = c.id.clone();
                            ui.close();
                        }
                    }
                });
            });
            if !own {
                shown.response.on_hover_text("Only who organizes it can put it in another calendar.");
            }
            ui.add_space(6.0);
            self.color_combo(ui, ed);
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
            bidi::text_edit(ui, &mut ed.description, theme::font(14.0), true, "description", |t| {
                t.hint_text("Add description").desired_rows(5).desired_width(f32::INFINITY)
            });
        });

        // ---- attachments
        self.attachments_ui(ui, ed);
    }

    /// Its color, or its calendar's.
    pub fn color_combo(&self, ui: &mut egui::Ui, ed: &mut Editor) {
        let cal_color = self.cal(&ed.cal_id).map_or(self.pal.accent, |c| rgb(c.color));
        let labels = self.settings.labels.clone();
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 7.0, ed.color_id.as_deref().and_then(event_color).unwrap_or(cal_color));
        let name = ed
            .color_id
            .as_deref()
            .and_then(|id| labels.iter().find(|l| l.color == id).map(|l| l.name.as_str()).or_else(|| EVENT_COLORS.iter().find(|c| c.0 == id).map(|c| c.1)))
            .unwrap_or("Calendar color");
        ComboBox::from_id_salt("color").selected_text(bidi::one_line(ui, name, 180.0)).width(140.0).show_ui(ui, |ui| {
            let mut pick = |ui: &mut egui::Ui, id: Option<String>, label: &str, col: Color32| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 6.0, col);
                    ui.selectable_value(&mut ed.color_id, id, bidi::one_line(ui, label, 260.0));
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
    }

    /// What else is on while it is: "At the same time: Lunch (12:00 – 13:00)".
    fn same_time(&self, ed: &Editor) -> Option<String> {
        if ed.all_day || ed.transparent || ed.length() <= 0 || ed.length() > 1440 {
            return None;
        }
        let (s, e) = Self::editor_times(ed);
        let own = |x: &Event| ed.key.as_ref() == Some(&x.key());
        let busy = |x: &Event| !x.all_day && !x.transparent && !x.declined() && x.cal_id != crate::tasks::TASKS_CAL;
        let list: Vec<Event> = self.events_between(ed.sd, ed.ed).into_iter().filter(|x| busy(x) && !own(x) && x.start < e && x.end > s).collect();
        let first = list.first()?;
        let more = if list.len() > 1 { format!(" and {} more", list.len() - 1) } else { String::new() };
        // (a title in the other direction keeps to itself)
        Some(format!("At the same time: {} ({}){more}", bidi::isolate(&first.title_or_default()), fmt_time_range(&first.start, &first.end, self.settings.use_24h)))
    }

    pub fn repeat_combo(&self, ui: &mut egui::Ui, ed: &mut Editor) {
        if ed.rule_loading.is_some() {
            ui.add(egui::Spinner::new().size(14.0));
            ui.label(RichText::new("Loading repeat…").color(self.pal.dim));
            return;
        }
        if ed.rule_unknown {
            ui.label(RichText::new(format!("{}  Repeats", icon::REPEAT)).color(self.pal.dim)).on_hover_text("How it repeats can't be shown or changed here.");
            return;
        }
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
                    count_edit(ui, pal, "interval", &mut r.interval, 99);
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
                    if (sd + Duration::days(1)).day() == 1 {
                        opts.push(("Monthly on the last day".into(), None, Some(-1)));
                    }
                    let (n, wd) = (recur::nth_in_month(sd), sd.weekday());
                    if let Some(ord) = ["first", "second", "third", "fourth"].get(n as usize - 1) {
                        opts.push((format!("Monthly on the {ord} {}", recur::wd_name(wd)), Some((n, wd)), None));
                    }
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
                        count_edit(ui, pal, "count", n, 730);
                        ui.label(if *n == 1 { "time" } else { "times" });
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
                    ui.add_space(32.0);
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
        let may_add = !ed.guest_only() || ed.guests_can_invite;
        if may_add {
            let mut add = false;
            ui.horizontal(|ui| {
                let w = ui.available_width() - 54.0;
                let r = bidi::text_edit(ui, &mut ed.guest_input, theme::font(14.0), false, "guests", |t| t.hint_text("Add guests (email)").desired_width(w));
                if r.changed() {
                    ed.guest_error = None;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    add = true;
                    r.request_focus();
                }
                add |= ui.button("Add").clicked();
            });
            let found = self.known_guests(ed);
            for (i, (mail, name)) in found.iter().enumerate() {
                let text = if name.is_empty() { mail.clone() } else { format!("{}  ·  {mail}", bidi::isolate(name)) };
                // (Enter takes the first one if what's typed isn't an address itself)
                let enter = add && i == 0 && !is_email(ed.guest_input.trim());
                let b = Button::new(bidi::one_line(ui, &text, ui.available_width() - 12.0)).frame(false);
                if ui.add(b).on_hover_text(mail).clicked() || enter {
                    ed.guest_input = mail.clone();
                    add = true;
                }
            }
            if add {
                ed.add_guests();
            }
            if let Some(e) = &ed.guest_error {
                ui.label(RichText::new(e).size(12.0).color(pal.danger));
            }
        }
        ui.add_space(4.0);
        if ed.guests.is_empty() {
            ui.label(RichText::new("No guests").color(pal.dim).size(12.5));
        } else {
            ui.label(RichText::new(guest_summary(&ed.guests)).size(12.0).color(pal.dim));
        }
        let mut remove = None;
        let may_change = !ed.guest_only();
        for (i, g) in ed.guests.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let (mark, c) = match g.status.as_str() {
                    "accepted" => (icon::CHECK, Color32::from_rgb(0x1e, 0x8e, 0x3e)),
                    "declined" => (icon::CLOSE, pal.danger),
                    "tentative" => (icon::HELP, pal.dim),
                    _ => ("", pal.dim),
                };
                ui.add_sized([14.0, 18.0], egui::Label::new(RichText::new(mark).size(10.0).color(c)));
                let mut name = bidi::isolate(g.name.as_ref().unwrap_or(&g.email));
                if g.organizer {
                    name.push_str(" · Organizer");
                }
                if g.optional {
                    name.push_str(" · Optional");
                }
                bidi::label(ui, &name, theme::font(13.0), pal.text, ui.available_width() - 56.0, 1).on_hover_text(&g.email);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !may_change && !(g.status == "needsAction" && !g.is_self && ed.orig.as_ref().is_some_and(|o| !o.attendees.contains(g))) {
                        return;
                    }
                    if !g.organizer && crate::app::small_icon(ui, icon::CLOSE, "Remove").clicked() {
                        remove = Some(i);
                    }
                    if !g.organizer && !g.is_self {
                        let tip = if g.optional { "Mark as required" } else { "Mark as optional" };
                        if crate::app::small_icon(ui, icon::PEOPLE, tip).clicked() {
                            g.optional = !g.optional;
                        }
                    }
                });
            });
        }
        if let Some(i) = remove {
            ed.guests.remove(i);
        }
        if ed.guests.is_empty() || !may_change {
            return; // nothing to set permissions for
        }
        ui.add_space(10.0);
        ui.label(RichText::new("Guest permissions").font(bold(13.0)));
        crate::theme::check(ui, &mut ed.guests_can_modify, "Modify event");
        crate::theme::check(ui, &mut ed.guests_can_invite, "Invite others");
        crate::theme::check(ui, &mut ed.guests_can_see, "See guest list");
    }

    /// People from your other events who match what's typed.
    fn known_guests(&self, ed: &mut Editor) -> Vec<(String, String)> {
        let typed = ed.guest_input.rsplit([',', ';']).next().unwrap_or_default().trim().to_lowercase();
        if typed.is_empty() {
            return vec![];
        }
        let known = ed.contacts.get_or_insert_with(|| {
            let mut seen: HashMap<String, (usize, String, String)> = HashMap::new();
            for a in self.buckets.values().flatten().flat_map(|e| &e.attendees).filter(|a| !a.is_self && is_email(&a.email) && !a.email.ends_with("calendar.google.com")) {
                let c = seen.entry(a.email.to_lowercase()).or_insert_with(|| (0, a.email.clone(), String::new()));
                c.0 += 1;
                if let Some(n) = a.name.as_ref().filter(|_| c.2.is_empty()) {
                    c.2 = n.clone();
                }
            }
            let mut v: Vec<_> = seen.into_values().collect();
            v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            v.into_iter().map(|c| (c.1, c.2)).collect()
        });
        let fits = |c: &&(String, String)| {
            let (mail, name) = (c.0.to_lowercase(), c.1.to_lowercase());
            (mail.starts_with(&typed) || name.split_whitespace().any(|w| w.starts_with(&typed)) || name.starts_with(&typed)) && mail != typed && !ed.guests.iter().any(|g| g.email.eq_ignore_ascii_case(&mail))
        };
        known.iter().filter(fits).take(5).cloned().collect()
    }
}

/// "3 guests · 1 yes · 1 maybe · 1 awaiting"
pub fn guest_summary(guests: &[Attendee]) -> String {
    let n = guests.len();
    let mut out = vec![if n == 1 { "1 guest".to_string() } else { format!("{n} guests") }];
    for (status, word) in [("accepted", "yes"), ("declined", "no"), ("tentative", "maybe"), ("needsAction", "awaiting")] {
        let n = guests.iter().filter(|g| g.status == status).count();
        if n > 0 {
            out.push(format!("{n} {word}"));
        }
    }
    out.join(" · ")
}

/// "−  2  +"
fn count_edit(ui: &mut egui::Ui, pal: theme::Pal, salt: &str, n: &mut u32, most: i64) {
    let mut v = *n as i64;
    let s = Steps { range: 1..=most, step: |_| 1, show: |v| v.to_string(), read: &|t| t.trim().parse().ok(), speed: 0.1, width: 34.0, tip: "" };
    if stepper(ui, pal, salt, &mut v, s) {
        *n = v as u32;
    }
}

/// Reads the repeat rule of a series master into the editor.
fn fill_rule(ed: &mut Editor, master: &Value) {
    let rule = edits::rule_here(master);
    ed.other_rec = master_lines(master).into_iter().filter(|l| !l.starts_with("RRULE:")).collect();
    ed.rule_unknown = rule.is_none() && !master_lines(master).is_empty();
    ed.orig_rule = rule;
    ed.rule = ed.usual_rule();
    ed.custom = ed.is_custom();
}

/// The repeat of a series, for a task made from it (starting at the converted occurrence).
/// A "N times" end counts from the series' first date, so it becomes the series' last date.
pub fn task_rule(master: &Value) -> Option<Rule> {
    let mut r = edits::rule_here(master)?;
    let first = api::parse_time_value(&master["start"]).map(|s| s.0.date_naive());
    if let (End::Count(n), Some(first)) = (&r.end, first) {
        let years = 2 * *n as i64 * r.interval.max(1) as i64;
        let last = r.occurrences(first, first, first + Duration::days(366 * years.min(100))).last().copied();
        r.end = last.map_or(End::Never, End::Until);
    }
    Some(r)
}

/// The days a series skips (`EXDATE` lines), as local dates.
pub fn skipped_days(master: &Value) -> Vec<NaiveDate> {
    let mut out: Vec<NaiveDate> = master_lines(master).iter().filter(|l| l.starts_with("EXDATE")).flat_map(|l| recur::dates_of(l, &recur::Place::Here)).collect();
    out.sort();
    out.dedup();
    out
}

fn fill_rule_for_task(ed: &mut Editor, master: &Value) {
    ed.task_skip = skipped_days(master);
    ed.rule = task_rule(master);
    ed.orig_rule = None;
    ed.other_rec.clear();
    ed.custom = ed.is_custom();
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
