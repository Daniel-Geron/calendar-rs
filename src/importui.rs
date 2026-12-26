//! Importing .ics files and adding holiday calendars, as in Google Calendar's settings
//! ("Import & export", "Browse calendars of interest").

use crate::api::{can_wait, parse_event, parse_time_value, status_of};
use crate::app::{App, Back, Modal, Msg, Undo};
use crate::bidi;
use crate::calendars::CalChange;
use crate::edits::{self, Google, Later, Step};
use crate::editor::master_lines;
use crate::ics::{self, Item};
use crate::model::*;
use crate::plansave::{each, pause, retrying};
use crate::planui::menu_row;
use crate::theme::{bold, font, icon};
use chrono::{DateTime, Duration, Utc};
use egui::{self, Align, Align2, Button, ComboBox, Key, Layout, RichText, Sense, pos2, vec2};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Mutex;

/// Holiday calendars Google publishes (checked to exist).
pub const HOLIDAYS: &[(&str, &str)] = &[
    ("Jewish holidays", "en.jewish"),
    ("Jewish holidays (Hebrew)", "iw.jewish"),
    ("Christian holidays", "en.christian"),
    ("Orthodox Christian holidays", "en.orthodox_christianity"),
    ("Muslim holidays", "en.islamic"),
    ("Hindu holidays", "en.hinduism"),
    ("Australia", "en.australian"),
    ("Austria", "en.austrian"),
    ("Belgium", "en.be"),
    ("Brazil", "en.brazilian"),
    ("Canada", "en.canadian"),
    ("China", "en.china"),
    ("Czechia", "en.czech"),
    ("Denmark", "en.danish"),
    ("Finland", "en.finnish"),
    ("France", "en.french"),
    ("Germany", "en.german"),
    ("Greece", "en.greek"),
    ("Hong Kong", "en.hong_kong"),
    ("Hungary", "en.hungarian"),
    ("India", "en.indian"),
    ("Indonesia", "en.indonesian"),
    ("Ireland", "en.irish"),
    ("Italy", "en.italian"),
    ("Japan", "en.japanese"),
    ("Malaysia", "en.malaysia"),
    ("Mexico", "en.mexican"),
    ("Netherlands", "en.dutch"),
    ("New Zealand", "en.new_zealand"),
    ("Norway", "en.norwegian"),
    ("Philippines", "en.philippines"),
    ("Poland", "en.polish"),
    ("Portugal", "en.portuguese"),
    ("Romania", "en.romanian"),
    ("Russia", "en.russian"),
    ("Saudi Arabia", "en.saudiarabian"),
    ("Singapore", "en.singapore"),
    ("South Korea", "en.south_korea"),
    ("Spain", "en.spain"),
    ("Sweden", "en.swedish"),
    ("Taiwan", "en.taiwan"),
    ("Turkey", "en.turkish"),
    ("Ukraine", "en.ukrainian"),
    ("United Arab Emirates", "en.ae"),
    ("United Kingdom", "en.uk"),
    ("United States", "en.usa"),
    ("Vietnam", "en.vietnamese"),
];

pub fn holiday_id(code: &str) -> String {
    format!("{code}#holiday@group.v.calendar.google.com")
}

/// What became of the events in a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imported {
    pub added: usize,
    /// They were there already, but not like this.
    pub updated: usize,
    pub same: usize,
    pub failed: usize,
    pub error: Option<String>,
    /// The ids of the new ones.
    ids: Vec<String>,
    /// What takes them out again.
    back: Vec<Step>,
}

/// An import on its way. When the connection breaks off, it goes on where it was.
struct Import {
    cal: String,
    /// The calendar's time zone.
    tz: Option<String>,
    items: Vec<Item>,
    /// What's in the calendar already: ids by `iCalUID`.
    there: Mutex<Option<HashMap<String, String>>>,
    /// The ids of those that Google didn't want by their `iCalUID`.
    own: Mutex<HashMap<String, String>>,
    /// Which ones are done, and how that went.
    state: Mutex<(Vec<bool>, Imported)>,
}

/// More than this many in a row that can't be imported: the others can't either.
const FAILED_MOST: usize = 10;

impl Import {
    fn new(cal: &str, tz: Option<String>, items: Vec<Item>) -> Import {
        let state = Mutex::new((vec![false; items.len()], Imported::default()));
        Import { cal: cal.into(), tz, items, there: Mutex::default(), own: Mutex::default(), state }
    }

    /// `said`: how many are done.
    fn run(&self, g: &(impl Google + Sync), said: impl Fn(usize) + Sync) -> Imported {
        let locked = |r: Result<(), String>| {
            let mut now = self.state.lock().unwrap_or_else(|e| e.into_inner()).1.clone();
            now.error = r.err().or(now.error);
            now
        };
        let mut there = self.there.lock().unwrap_or_else(|e| e.into_inner());
        if there.is_none() {
            *there = match g.uids(&self.cal) {
                Ok(x) => Some(x),
                Err(e) => return locked(Err(e)),
            };
        }
        let there = there.clone().unwrap_or_default();
        let todo: Vec<usize> = self.state.lock().unwrap_or_else(|e| e.into_inner()).0.iter().enumerate().filter(|(_, done)| !**done).map(|x| x.0).collect();
        let wait = |s: f32| pause(s);
        let (_, stopped) = each(&todo, |i| {
            let r = retrying(&wait, || self.bring(g, &self.items[*i], &there));
            if let Err(e) = &r {
                if can_wait(e) {
                    return Err(e.clone());
                }
            }
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (done, now) = &mut *state;
            done[*i] = true;
            match r {
                Ok((id, back)) => {
                    match id {
                        Some(id) => {
                            now.added += 1;
                            now.ids.push(id);
                        }
                        None if back.is_empty() => now.same += 1,
                        None => now.updated += 1,
                    }
                    now.back.extend(back);
                }
                Err(e) => {
                    now.failed += 1;
                    now.error.get_or_insert(e.clone());
                    if now.failed >= FAILED_MOST && now.failed == done.iter().filter(|d| **d).count() {
                        return Err(e);
                    }
                }
            }
            said(done.iter().filter(|d| **d).count());
            Ok(())
        });
        let mut now = locked(stopped.map_or(Ok(()), Err));
        if now.error.as_ref().is_some_and(|e| !can_wait(e)) {
            now.failed = self.items.len() - now.added - now.updated - now.same;
        }
        now
    }

    /// Brings one event into the calendar. Gives its id if it's new there, and what takes it back.
    /// (Doing it again changes nothing.)
    fn bring(&self, g: &impl Google, item: &Item, there: &HashMap<String, String>) -> Result<(Option<String>, Vec<Step>), String> {
        let mut back = vec![];
        let (id, new) = match there.get(&item.uid) {
            Some(id) => {
                back.extend(self.update(g, id, item, false)?);
                (id.clone(), false)
            }
            None => (self.add(g, item)?, true),
        };
        for (at, what) in &item.changed {
            let one = format!("{id}_{}", at.stamp());
            let done = match what {
                Some(x) => self.update(g, &one, x, new),
                None => self.cancel(g, one, new),
            };
            match (done, what) {
                (Ok(step), _) => back.extend(step.filter(|_| !new)),
                // it isn't one of them any more: an event of its own
                (Err(e), what) if matches!(status_of(&e), 400 | 404 | 410) => {
                    let own = what.as_ref().map(|x| Item { uid: format!("{}-{}", item.uid, at.stamp()), ..x.clone() });
                    if let Some(own) = own.filter(|x| !there.contains_key(&x.uid)) {
                        back.push(Step::Delete { cal: self.cal.clone(), id: self.add(g, &own)? });
                    }
                }
                (Err(e), _) => return Err(e),
            }
        }
        if new {
            back.push(Step::Delete { cal: self.cal.clone(), id: id.clone() });
        }
        Ok((new.then_some(id), back))
    }

    /// Takes one out of a series, if it's still there. Gives what brings it back.
    fn cancel(&self, g: &impl Google, id: String, new: bool) -> Result<Option<Step>, String> {
        if !new && gone(&g.get(&self.cal, &id)?) {
            return Ok(None);
        }
        g.delete(&self.cal, &id)?;
        Ok(Some(Step::Patch { cal: self.cal.clone(), id, body: json!({ "status": "confirmed" }), guests: None }))
    }

    fn add(&self, g: &impl Google, item: &Item) -> Result<String, String> {
        let mut body = item.body(self.tz.as_deref());
        body["iCalUID"] = json!(item.uid);
        match g.import(&self.cal, &body) {
            // (it was here before and was changed since, or Google doesn't like its name)
            Err(e) if matches!(status_of(&e), 400 | 409) => {
                body.as_object_mut().map(|o| o.remove("iCalUID"));
                let id = self.own.lock().unwrap_or_else(|e| e.into_inner()).entry(item.uid.clone()).or_insert_with(edits::new_id).clone();
                body["id"] = json!(id);
                match g.insert(&self.cal, &body) {
                    // (it did get there the last time)
                    Err(x) if status_of(&x) == 409 => Ok(id),
                    Err(x) if can_wait(&x) => Err(x),
                    r => r.map(|_| id).map_err(|_| e),
                }
            }
            r => r,
        }
    }

    /// Changes an event that's there already to what the file says, unless it was changed in the
    /// calendar since. Only what's different: guests, colors and notifications stay. Gives what
    /// takes it back. (`new`: it has just been added.)
    fn update(&self, g: &impl Google, id: &str, item: &Item, new: bool) -> Result<Option<Step>, String> {
        let now = g.get(&self.cal, id)?;
        let updated = now["updated"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok());
        let newer = item.modified.zip(updated).is_some_and(|(file, here)| here.with_timezone(&Utc) > file + Duration::seconds(2));
        let (mut to, was) = differences(&item.body(self.tz.as_deref()), &now, !new);
        if gone(&now) {
            to.insert("status".into(), json!("confirmed"));
        }
        if to.is_empty() || newer && !new {
            return Ok(None);
        }
        g.patch(&self.cal, id, &Value::Object(to))?;
        let (cal, id) = (self.cal.clone(), id.to_string());
        Ok(Some(if gone(&now) { Step::Delete { cal, id } } else { Step::Patch { cal, id, body: Value::Object(was), guests: None } }))
    }
}

/// It was deleted. (Google still knows about it.)
fn gone(v: &Value) -> bool {
    v["status"].as_str() == Some("cancelled")
}

/// What the file has (`new`) that the event in the calendar (`now`) hasn't, and what's there
/// instead.
fn differences(new: &Value, now: &Value, whole: bool) -> (Map<String, Value>, Map<String, Value>) {
    let (mut to, mut was) = (Map::new(), Map::new());
    for (k, none) in [("summary", ""), ("description", ""), ("location", ""), ("transparency", "opaque"), ("visibility", "default")] {
        let text = |v: &Value| v[k].as_str().unwrap_or(none).trim().to_string();
        if !new[k].is_null() && text(new) != text(now) {
            to.insert(k.into(), new[k].clone());
            was.insert(k.into(), now[k].clone());
        }
    }
    let rules = |v: &Value| {
        let mut lines = master_lines(v);
        lines.iter_mut().filter(|l| l.starts_with("RRULE:")).for_each(|l| {
            let mut parts: Vec<&str> = l["RRULE:".len()..].split(';').collect();
            parts.sort();
            *l = parts.join(";");
        });
        lines.sort();
        lines
    };
    let times = |v: &Value| (parse_time_value(&v["start"]), parse_time_value(&v["end"]));
    let repeats = whole && rules(new) != rules(now);
    if times(new) != times(now) || repeats {
        for k in ["start", "end"] {
            // (what isn't there has to be taken away)
            let all = |v: &Value| json!({ "date": v[k]["date"], "dateTime": v[k]["dateTime"], "timeZone": v[k]["timeZone"] });
            to.insert(k.into(), all(new));
            was.insert(k.into(), all(now));
        }
    }
    if repeats {
        to.insert("recurrence".into(), json!(master_lines(new)));
        was.insert("recurrence".into(), json!(master_lines(now)));
    }
    (to, was)
}

fn events(n: usize) -> String {
    if n == 1 { "1 event".into() } else { format!("{n} events") }
}

impl Imported {
    fn said(&self) -> String {
        let error = self.error.as_deref().unwrap_or("Something went wrong.");
        let mut parts = vec![];
        if self.added > 0 {
            parts.push(format!("Imported {}", events(self.added)));
        }
        if self.updated > 0 {
            parts.push(format!("Updated {}", events(self.updated)));
        }
        match self.same {
            0 => {}
            1 if parts.is_empty() && self.failed == 0 => return "This event is in your calendar already".into(),
            _ if parts.is_empty() && self.failed == 0 => return "These events are in your calendar already".into(),
            1 => parts.push("1 was there already".into()),
            n => parts.push(format!("{n} were there already")),
        }
        if self.failed > 0 {
            parts.push(format!("{} couldn't be imported: {error}", events(self.failed)));
        }
        parts.join(". ")
    }
}

impl App {
    pub fn on_ics_picked(&mut self, r: Result<(String, ics::Parsed), String>) {
        match r {
            Err(e) => self.notify(e),
            Ok((name, p)) if p.items.is_empty() => self.notify(format!("There are no events to import in {name}")),
            Ok((name, mut p)) => {
                p.items.sort_by_key(|x| x.start.utc());
                let cal = self.default_cal().unwrap_or_default();
                self.modal = Some(Modal::Import { name, items: p.items, skipped: p.skipped, cal });
            }
        }
    }

    /// The import dialog: what the file holds and which calendar gets it.
    pub fn import_ui(&mut self, ui: &mut egui::Ui, name: &str, items: &[Item], skipped: usize, cal: &mut String, keep: &mut bool) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let list_open = egui::Popup::is_any_open(ui.ctx());
        ui.set_width(480.0);
        ui.label(RichText::new("Import events").size(20.0));
        let what = events(items.len());
        crate::app::bidi_text(ui, &format!("{what} in {}", bidi::file_name(name)), font(14.0), pal.dim, 1);
        if skipped > 0 {
            ui.label(RichText::new(format!("{skipped} that {} cancelled {} left out", if skipped == 1 { "was" } else { "were" }, if skipped == 1 { "is" } else { "are" })).size(12.0).color(pal.dim));
        }
        ui.add_space(8.0);
        let room = (ui.ctx().content_rect().height() - 330.0).clamp(80.0, 300.0);
        egui::ScrollArea::vertical().max_height(room).auto_shrink([false, true]).show_rows(ui, 24.0, items.len(), |ui, rows| {
            for it in &items[rows] {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                let s = it.start.local();
                let when = if it.all_day() { day_label(s.date_naive()) } else { format!("{}  {}", day_label(s.date_naive()), fmt_time(&s, h24)) };
                let p = ui.painter();
                p.text(r.left_center(), Align2::LEFT_CENTER, when, font(12.0), pal.dim);
                let left = r.left() + 160.0;
                let title = if it.title.is_empty() { "(No title)" } else { it.title.as_str() };
                let g = bidi::galley(p, title, font(13.5), pal.text, r.right() - left - 24.0, 1);
                p.galley(pos2(bidi::left_x(&g, left), r.center().y - g.size().y / 2.0), g, pal.text);
                if !it.recurrence.is_empty() {
                    p.text(pos2(r.right() - 10.0, r.center().y), Align2::CENTER_CENTER, icon::REPEAT, font(12.0), pal.dim);
                }
            }
        });
        ui.add_space(10.0);
        let cals: Vec<Calendar> = self.calendars.iter().filter(|c| c.writable).cloned().collect();
        ui.horizontal(|ui| {
            ui.label("Add to calendar");
            let shown = cals.iter().find(|c| c.id == *cal).map_or("", |c| c.name.as_str());
            ComboBox::from_id_salt("import_cal").selected_text(bidi::one_line(ui, shown, 200.0)).width(230.0).show_ui(ui, |ui| {
                for c in &cals {
                    if menu_row(ui, pal, rgb(c.color), &c.name, c.id == *cal).clicked() {
                        *cal = c.id.clone();
                        ui.close();
                    }
                }
            });
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let go = Button::new(RichText::new(format!("Import {what}")).color(pal.on_accent).font(bold(13.0))).fill(pal.accent).corner_radius(16);
            let enter = !list_open && ui.input(|i| i.key_pressed(Key::Enter));
            if ui.add_enabled(!cal.is_empty(), go).clicked() || (enter && !cal.is_empty()) {
                self.import_items(items.to_vec(), cal.clone());
                *keep = false;
            }
            if ui.button("Cancel").clicked() {
                *keep = false;
            }
        });
    }

    /// Goes to the first of these events that isn't over (or the last one), unless some of them are
    /// on the screen: it would look like nothing happened.
    fn go_to_items(&mut self, items: &[Item]) {
        let day = |i: &Item| i.start.local().date_naive();
        let last = |i: &Item| i.end.local().date_naive() - Duration::days(i.all_day() as i64);
        let (from, to) = self.visible_range();
        // (a repeating one is taken to go on)
        if items.iter().any(|i| day(i) <= to && (day(i).max(last(i)) >= from || !i.recurrence.is_empty())) {
            return;
        }
        let next = items.iter().map(day).filter(|d| *d >= self.today).min();
        if let Some(d) = next.or(items.iter().map(day).max()) {
            self.go_to(d);
        }
    }

    pub fn import_items(&mut self, items: Vec<Item>, cal: String) {
        self.show_calendar(&cal);
        self.go_to_items(&items);
        let tz = self.cal(&cal).and_then(|c| c.time_zone.clone());
        if self.demo {
            // (just here)
            let mut done = Imported { added: items.len(), ..Default::default() };
            for it in &items {
                let (id, mut body) = (edits::new_id(), it.body(tz.as_deref()));
                body["id"] = json!(id);
                if it.recurrence.is_empty() {
                    parse_event(&cal, body).into_iter().for_each(|e| self.insert_local(e));
                } else {
                    self.show_series((cal.clone(), id.clone()), body);
                }
                done.ids.push(id);
            }
            return self.on_imported(cal, done);
        }
        let n = items.len();
        self.notify_busy(format!("Importing {}…", events(n)));
        let (job, tx, ctx) = (Import::new(&cal, tz, items), self.tx.clone(), self.ctx.clone());
        self.change(vec![cal.clone()], move |api| {
            let done = job.run(api, |i| {
                if i % 5 == 0 {
                    let _ = tx.send(Msg::Progress(format!("Imported {i} of {n} events…")));
                    ctx.request_repaint();
                }
            });
            Msg::Imported { cal: cal.clone(), done }
        });
    }

    pub fn on_imported(&mut self, cal: String, done: Imported) {
        if self.settings.notifications && !self.demo {
            crate::notify::poke_agent();
        }
        self.unsaved |= done.failed > 0;
        let said = done.said();
        if done.back.is_empty() && done.ids.is_empty() {
            return self.notify(said);
        }
        let steps = Later::new(Mutex::new(done.back.into_iter().rev().collect()));
        let hide = done.ids.into_iter().map(|id| (cal.clone(), id)).collect();
        self.notify_undo(&said, Undo::Edit(Box::new(Back::of(steps, vec![cal], hide, "Import undone"))));
    }

    /// "Holidays": a list of Google's holiday calendars to add (or take off again) with one click.
    pub fn holidays_ui(&mut self, ui: &mut egui::Ui, keep: &mut bool) {
        let pal = self.pal;
        ui.set_width(380.0);
        ui.label(RichText::new("Holiday calendars").size(20.0));
        ui.label(RichText::new("Add a country's public holidays or religious holidays to your calendar list.").size(12.0).color(pal.dim));
        ui.add_space(8.0);
        let room = (ui.ctx().content_rect().height() - 230.0).clamp(120.0, 420.0);
        egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
            for (name, code) in HOLIDAYS {
                let id = holiday_id(code);
                ui.horizontal(|ui| {
                    ui.set_min_height(28.0);
                    let label = if name.contains("holidays") { name.to_string() } else { format!("Holidays in {name}") };
                    ui.label(RichText::new(&label).size(13.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(8.0);
                        if self.cal(&id).is_some() {
                            if ui.add(Button::new(RichText::new("Remove").color(pal.dim)).frame(false)).clicked() {
                                self.change_calendar(CalChange::Remove(id), &format!("{label} removed"));
                            }
                            ui.label(RichText::new(icon::CHECK).size(12.0).color(pal.accent));
                        } else if ui.button("Add").clicked() {
                            let new = Calendar { id, name: label.clone(), selected: true, ..Default::default() };
                            self.change_calendar(CalChange::Add(Box::new(new)), &format!("{label} added"));
                        }
                    });
                });
            }
        });
        ui.add_space(8.0);
        if ui.button("Done").clicked() {
            *keep = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edittest::{Pretend, Trouble, seen};
    use chrono::NaiveDate;

    /// A dentist, a holiday, and a weekly class: of its days one is left out, one was moved, one
    /// was cancelled and one isn't one of them.
    const FILE: &str = "BEGIN:VCALENDAR
BEGIN:VEVENT
UID:dentist
SUMMARY:Dentist
LOCATION:Main street 5
DTSTART;TZID=Asia/Jerusalem:20270105T090000
DTEND;TZID=Asia/Jerusalem:20270105T093000
LAST-MODIFIED:20261220T100000Z
END:VEVENT
BEGIN:VEVENT
UID:holiday
SUMMARY:Holiday
DTSTART;VALUE=DATE:20270107
DTEND;VALUE=DATE:20270109
END:VEVENT
BEGIN:VEVENT
UID:class
SUMMARY:Class
DTSTART;TZID=Asia/Jerusalem:20270104T180000
DTEND;TZID=Asia/Jerusalem:20270104T190000
RRULE:FREQ=WEEKLY;COUNT=6;BYDAY=MO
EXDATE;TZID=Asia/Jerusalem:20270111T180000
END:VEVENT
BEGIN:VEVENT
UID:class
SUMMARY:Class (long)
RECURRENCE-ID;TZID=Asia/Jerusalem:20270118T180000
DTSTART;TZID=Asia/Jerusalem:20270119T180000
DTEND;TZID=Asia/Jerusalem:20270119T200000
END:VEVENT
BEGIN:VEVENT
UID:class
STATUS:CANCELLED
RECURRENCE-ID;TZID=Asia/Jerusalem:20270125T180000
DTSTART;TZID=Asia/Jerusalem:20270125T180000
END:VEVENT
BEGIN:VEVENT
UID:class
SUMMARY:Class (extra)
RECURRENCE-ID;TZID=Asia/Jerusalem:20270128T180000
DTSTART;TZID=Asia/Jerusalem:20270129T180000
DTEND;TZID=Asia/Jerusalem:20270129T190000
END:VEVENT
END:VCALENDAR
";

    const THERE: [&str; 6] = [
        "a: Class 2027-01-04 18:00 – 2027-01-04 19:00",
        "a: Dentist 2027-01-05 09:00 – 2027-01-05 09:30",
        "a: Holiday 2027-01-07 – 2027-01-09",
        "a: Class (long) 2027-01-19 18:00 – 2027-01-19 20:00",
        "a: Class (extra) 2027-01-29 18:00 – 2027-01-29 19:00",
        "a: Class 2027-02-01 18:00 – 2027-02-01 19:00",
    ];

    fn shown(g: &Pretend) -> Vec<String> {
        let d = |m, d| NaiveDate::from_ymd_opt(2027, m, d).unwrap();
        seen(&g.shown(d(1, 1), d(2, 7)))
    }

    /// Imports a file, however bad the connection is.
    fn import(g: &Pretend, file: &str) -> Imported {
        let job = Import::new("a", Some("Asia/Jerusalem".into()), ics::parse(file.as_bytes()).items);
        for _ in 0..200 {
            let done = job.run(g, |_| {});
            if done.error.as_ref().is_none_or(|e| !can_wait(e)) {
                return done;
            }
        }
        panic!("it never gets there");
    }

    fn undo(g: &Pretend, done: Imported) {
        for s in done.back.iter().rev() {
            while s.run(g).is_err_and(|e| can_wait(&e)) {}
        }
    }

    #[test]
    fn files() {
        for bad in [false, true] {
            let g = Pretend::with(vec![], move |nr, _| match nr * 7 % 5 {
                0 if bad => Trouble::Lost,
                3 if bad => Trouble::Offline,
                _ => Trouble::No,
            });
            let done = import(&g, FILE);
            assert_eq!((done.added, done.updated, done.same, done.failed, &done.error), (3, 0, 0, 0, &None), "{bad}");
            assert_eq!(done.said(), "Imported 3 events");
            assert_eq!(shown(&g), THERE, "{bad}");
            // once more, and only what's not there already comes
            let again = import(&g, FILE);
            assert_eq!((again.added, again.updated, again.same), (0, 0, 3), "{bad}: {again:?}");
            assert_eq!(again.said(), "These events are in your calendar already");
            assert!(again.back.is_empty() && shown(&g) == THERE);
            undo(&g, done);
            assert!(shown(&g).is_empty(), "{bad}: {:?}", shown(&g));
            // what was deleted can be imported again
            let done = import(&g, FILE);
            assert_eq!((done.added, done.failed), (3, 0), "{bad}: {done:?}");
            assert_eq!(shown(&g), THERE, "{bad}");
        }
    }

    #[test]
    fn a_newer_file() {
        let g = Pretend::new(vec![]);
        import(&g, FILE);
        let id = |uid: &str| g.uids("a").unwrap()[uid].clone();
        // the notifications were chosen here
        let own = json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": 5 }] });
        g.patch("a", &id("dentist"), &json!({ "reminders": own })).unwrap();
        let newer = FILE.replace("20270105T09", "20270105T11").replace("20261220T100000Z", "20261226T100000Z").replace("SUMMARY:Class\n", "SUMMARY:Course\n").replace("COUNT=6", "COUNT=4");
        let done = import(&g, &newer);
        assert_eq!((done.added, done.updated, done.same), (0, 2, 1));
        assert_eq!(done.said(), "Updated 2 events. 1 was there already");
        assert_eq!(shown(&g)[0], "a: Course 2027-01-04 18:00 – 2027-01-04 19:00");
        assert_eq!(shown(&g)[1], "a: Dentist 2027-01-05 11:00 – 2027-01-05 11:30");
        assert_eq!(shown(&g).len(), 5);
        assert_eq!(g.get("a", &id("dentist")).unwrap()["reminders"], own);
        undo(&g, done);
        assert_eq!(shown(&g), THERE);
        // it was changed in the calendar since: that stays
        *g.now.lock().unwrap() += Duration::days(9);
        g.patch("a", &id("dentist"), &json!({ "summary": "Dentist!" })).unwrap();
        let done = import(&g, &newer);
        assert_eq!((done.updated, done.same), (1, 2));
        assert!(shown(&g).contains(&"a: Dentist! 2027-01-05 09:00 – 2027-01-05 09:30".to_string()));
    }

    /// One of a series that was deleted here comes back with the file, and goes away again.
    #[test]
    fn deleted_here() {
        let g = Pretend::new(vec![]);
        import(&g, FILE);
        let class = g.uids("a").unwrap()["class"].clone();
        g.delete("a", &format!("{class}_20270118T160000Z")).unwrap();
        let left = shown(&g);
        assert_eq!(left.len(), 5);
        let done = import(&g, FILE);
        assert_eq!((done.updated, done.same), (1, 2));
        assert_eq!(shown(&g), THERE);
        undo(&g, done);
        assert_eq!(shown(&g), left);
    }

    #[test]
    fn files_google_turns_down() {
        // (it stops soon when nothing works)
        let many: String = (1..=40).map(|i| format!("BEGIN:VEVENT\nUID:{i}\nSUMMARY:No {i}\nDTSTART;VALUE=DATE:20270104\nEND:VEVENT\n")).collect();
        let g = Pretend::with(vec![], |nr, _| if nr == 0 { Trouble::No } else { Trouble::Refused(403) });
        let done = import(&g, &many);
        assert_eq!((done.added, done.failed), (0, 40));
        assert!(g.log.lock().unwrap().len() < 20);
        assert_eq!(done.said(), "40 events couldn't be imported: Google Calendar error 403: no");
        // only one doesn't work: the others come
        let g = Pretend::with(vec![], |_, what| if what == "import 7" { Trouble::Refused(403) } else { Trouble::No });
        let done = import(&g, &many);
        assert_eq!(done.said(), "Imported 39 events. 1 event couldn't be imported: Google Calendar error 403: no");
        undo(&g, done);
        assert!(shown(&g).is_empty());
    }
}
