//! Birthdays. Google has them in the main calendar, but its website lists them as a calendar of
//! their own, and so does this. (Other apps aren't told about such a calendar, so it's made up
//! here, like the one for tasks.) They're on one whole day, every year, and Google lets little else
//! about them be changed. Those of contacts get their day from Google Contacts.

use crate::api::{parse_event, parse_time_value};
use crate::app::{App, Scope};
use crate::auth::enc;
use crate::edits::{self, Both, Change, Edit, Step};
use crate::editor::{Editor, master_lines};
use crate::inputs;
use crate::model::*;
use crate::remind::describe_reminder;
use crate::theme::{font, icon};
use crate::{bidi, views};
use chrono::{Datelike, Duration, NaiveDate};
use egui::{self, Button, Key, RichText, Sense};
use serde_json::{Map, Value, json};

/// The calendar they're in.
pub const BIRTHDAYS_CAL: &str = "__birthdays";
/// `event_type` of a birthday (and of other days in Google Contacts, like an anniversary).
pub const BIRTHDAY: &str = "birthday";
const COLOR: [u8; 3] = [0x33, 0xb6, 0x79];

/// Notifications at 9:00, in minutes before the day begins: a week before, the day before, and on
/// the day itself.
const WEEK_BEFORE: i64 = 7 * 1440 - 540;
const DAY_BEFORE: i64 = 1440 - 540;
const ON_THE_DAY: i64 = -540;

/// The "Birthdays" entry in the list of calendars.
pub fn calendar() -> Calendar {
    Calendar { id: BIRTHDAYS_CAL.into(), name: "Birthdays".into(), color: COLOR, selected: true, ..Default::default() }
}

/// Gives that entry the color that was chosen here for it.
pub fn paint(cals: &mut [Calendar], color: Option<[u8; 3]>) {
    if let (Some(c), Some(color)) = (cals.iter_mut().find(|c| c.id == BIRTHDAYS_CAL), color) {
        c.color = color;
    }
}

/// Takes the birthdays out of the main calendar's events: they're listed apart.
pub fn apart(cals: &[Calendar], v: &mut Vec<Event>) {
    let listed = cals.iter().any(|c| c.id == BIRTHDAYS_CAL);
    if let Some(main) = cals.iter().find(|c| listed && c.primary) {
        v.retain(|e| !e.birthday() || e.cal_id != main.id);
    }
}

// ---------------------------------------------------------------------------
// The way Google has them

fn popup(minutes: i64) -> Reminder {
    Reminder { method: "popup".into(), minutes }
}

/// Whose it is, if its day comes from elsewhere: a contact ("people/c12345"), or you ("self").
pub fn whose(properties: &Value) -> Option<String> {
    let own = (properties["type"].as_str() == Some("self")).then_some("self");
    properties["contact"].as_str().or(own).map(String::from)
}

/// Google's usual notifications are a week before and on the day. It tells other apps only about
/// those that come before the day, so the other one is put back here.
pub fn on_the_day(ev: &mut Event) {
    if ev.reminders.contains(&popup(WEEK_BEFORE)) && ev.reminders.iter().all(|r| r.minutes >= 0) {
        ev.reminders.push(popup(ON_THE_DAY));
    }
}

fn leap_day(d: NaiveDate) -> bool {
    (d.month(), d.day()) == (2, 29)
}

/// How one on that day repeats. (Google takes just these two.)
fn rule(day: NaiveDate) -> &'static str {
    if leap_day(day) { "RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=-1" } else { "RRULE:FREQ=YEARLY" }
}

/// It has the rule for February 29.
fn on_the_last(master: &Value) -> bool {
    master_lines(master).iter().any(|l| l.contains("BYMONTHDAY"))
}

fn on(day: NaiveDate) -> Map<String, Value> {
    let date = |d: NaiveDate| json!({ "date": d.format("%Y-%m-%d").to_string() });
    Map::from_iter([("start".into(), date(day)), ("end".into(), date(day + Duration::days(1)))])
}

/// A new one, with its id.
pub fn body(name: &str, day: NaiveDate, color: Option<&str>) -> Value {
    let mut v = json!({
        "id": edits::new_id(),
        "eventType": BIRTHDAY,
        "summary": name,
        "recurrence": [rule(day)],
        "visibility": "private",
        "transparency": "transparent",
        // (Google doesn't let other apps set one for the day itself)
        "reminders": { "useDefault": false, "overrides": [popup(WEEK_BEFORE), popup(DAY_BEFORE)] },
    });
    for (k, x) in on(day) {
        v[k] = x;
    }
    if let Some(c) = color {
        v["colorId"] = json!(c);
    }
    v
}

pub fn is(master: &Value) -> bool {
    master["eventType"].as_str() == Some(BIRTHDAY)
}

/// What a new one like it needs. (Google takes nothing else about birthdays.)
pub fn like(master: &Value) -> Value {
    let keep = ["eventType", "summary", "start", "end", "recurrence", "visibility", "transparency", "colorId", "reminders"];
    Value::Object(keep.iter().filter(|k| !master[**k].is_null()).map(|k| (k.to_string(), master[*k].clone())).collect())
}

/// Since when it's on this day of the year, if it was there since `was` on another one. (Not every
/// year has a February 29.)
fn since(was: NaiveDate, day: NaiveDate) -> NaiveDate {
    (0..=8).find_map(|i| NaiveDate::from_ymd_opt(was.year() - i, day.month(), day.day())).unwrap_or(day)
}

/// The steps that put one (`id`) on another day of the year, with what else is changed about it.
pub fn to_day(cal: &str, id: &str, master: &Value, c: &Change, day: NaiveDate, new_id: &str) -> Result<Vec<Both>, String> {
    let was = parse_time_value(&master["start"]).ok_or("Couldn't read the birthday")?.0.date_naive();
    let now = since(was, day);
    let (cal, id) = (cal.to_string(), id.to_string());
    if on_the_last(master) == leap_day(now) {
        let mut old: Map<String, Value> = c.body.keys().map(|k| (k.clone(), master[k].clone())).collect();
        old.extend(on(was));
        let mut new = c.body.clone();
        new.extend(on(now));
        let patch = |b: Map<String, Value>| Step::Patch { cal: cal.clone(), id: id.clone(), body: b.into(), guests: None };
        return Ok(vec![(patch(new), patch(old))]);
    }
    // (February 29 has a rule of its own, and Google only takes that for a new one)
    let mut new = like(master);
    for (k, v) in c.body.clone().into_iter().chain(on(now)) {
        new[k] = v;
    }
    (new["id"], new["recurrence"]) = (json!(new_id), json!([rule(now)]));
    let mut again = like(master);
    again["id"] = json!(edits::new_id());
    Ok(vec![edits::adding(&cal, crate::api::strip_null(new)), (Step::Delete { cal: cal.clone(), id: id.clone() }, Step::Restore { cal, id, body: again })])
}

// ---------------------------------------------------------------------------
// In the app

/// Where its day comes from if that's not here: in words, and the page where it is.
pub fn source(ev: &Event) -> Option<(&'static str, String)> {
    let who = ev.contact.as_deref()?;
    Some(match who.strip_prefix("people/") {
        Some(id) => ("From Google Contacts", format!("https://contacts.google.com/person/{}", enc(id))),
        None => ("Your own, from your Google Account", "https://myaccount.google.com/personal-info".into()),
    })
}

impl App {
    pub fn new_birthday(&mut self, day: NaiveDate) {
        self.close_quick();
        self.popup = None;
        let mut e = self.blank_editor(BIRTHDAYS_CAL.into(), local_midnight(day), local_midnight(day + Duration::days(1)), true);
        (e.birthday, e.picker) = (true, 1);
        self.editor = Some(e);
    }

    /// Changes it for every year.
    pub fn change_birthday(&mut self, old: Event, c: Change, said: &str, draft: Option<Box<Editor>>) {
        if c.is_empty() {
            return;
        }
        if old.recurring() {
            self.edit_series(old, Edit::Change(Box::new(c)), Scope::All, said, draft);
        } else {
            self.change_event(old, &c, said, draft);
        }
    }

    pub fn save_birthday(&mut self, ed: &mut Editor) -> bool {
        let name = ed.title.trim().to_string();
        if name.is_empty() {
            ed.error = Some("Whose birthday is it?".into());
            return false;
        }
        let draft = Some(Box::new(ed.clone()));
        let Some(old) = ed.orig.clone() else {
            // (the next February 29 can be years away, but there's a birthday before that)
            let day = if leap_day(ed.sd) { since(self.today, ed.sd) } else { ed.sd };
            let body = body(&name, day, ed.color_id.as_deref());
            let Some(ev) = parse_event(BIRTHDAYS_CAL, body.clone()) else { return false };
            self.add_event(ev, body, "Birthday added", draft);
            return true;
        };
        let mut new = Event { color_id: ed.color_id.clone(), ..old.clone() };
        if name != old.title.trim() {
            new.title = name;
        }
        if ed.sd != old.start_date() {
            (new.start, new.end) = Self::editor_times(ed);
        }
        let c = Change::between(&old, &new);
        self.change_birthday(old, c, "Birthday saved", draft);
        true
    }

    /// The editor's fields, below the name.
    pub fn birthday_main(&mut self, ui: &mut egui::Ui, ed: &mut Editor, monday: bool) {
        let (pal, h24) = (self.pal, self.settings.use_24h);
        let ic = |ui: &mut egui::Ui, s: &str| {
            ui.add_sized([24.0, 30.0], egui::Label::new(RichText::new(s).size(16.0).color(pal.dim)));
        };

        // ---- the day
        let orig = ed.orig.clone();
        let from = orig.as_ref().and_then(source);
        // (February 29 is shown on the 28th in most years)
        let series = orig.as_ref().and_then(|o| self.masters.get(&(o.cal_id.clone(), o.recurring_event_id.clone()?)));
        let leap = orig.as_ref().map(Event::start_date).filter(|_| series.is_some_and(on_the_last));
        let day = if leap == Some(ed.sd) { "February 29".into() } else { ed.sd.format("%B %-d").to_string() };
        let choose = |ed: &mut Editor, d: NaiveDate| {
            // (someone who picks that 28th means the 28th: that's a change)
            let same = leap == Some(d) && d.day() == 28;
            ed.set_day(d.with_year(d.year() - same as i32).unwrap_or(d));
        };
        let every_year = |ui: &mut egui::Ui| ui.label(RichText::new("every year").color(pal.dim));
        ui.horizontal_top(|ui| {
            ic(ui, icon::CALENDAR);
            ui.vertical(|ui| {
                if let Some((text, page)) = &from {
                    (ui.spacing_mut().interact_size.y, ui.spacing_mut().item_spacing.y) = (0.0, 4.0);
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(day);
                        every_year(ui);
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{text}.")).size(12.0).color(pal.dim));
                        if ui.link(RichText::new("Change the day there").size(12.0)).clicked() {
                            let _ = open_web(page);
                        }
                    });
                    return;
                }
                ui.horizontal(|ui| {
                    // (Tab goes on to the box below it when that's there)
                    let button = Button::selectable(ed.picker == 1, day).sense(if ed.picker == 1 { Sense::CLICK } else { Sense::click() });
                    if ui.add(button).on_hover_text("Choose the day").clicked() {
                        ed.picker = if ed.picker == 1 { 0 } else { 1 };
                        ed.picker_month = month_start(ym_of(ed.sd));
                        ed.typed_day.clear();
                    }
                    every_year(ui);
                });
                if ed.picker != 1 {
                    return;
                }
                let r = bidi::text_edit(ui, &mut ed.typed_day, font(14.0), false, "birthday", |t| t.hint_text("25/12, or choose it below").desired_width(204.0));
                if let Some(d) = inputs::read_day(&ed.typed_day, self.today).filter(|_| r.changed()) {
                    choose(ed, d);
                    ed.picker_month = month_start(ym_of(d));
                }
                let entered = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !ed.typed_day.trim().is_empty();
                let clicked = views::mini_month(ui, "birthday", &mut ed.picker_month, ed.sd, self.today, monday, pal, None, true, None);
                if let Some(d) = clicked {
                    choose(ed, d);
                }
                if clicked.is_some() || entered {
                    ed.picker = 0;
                }
            });
        });

        // ---- notifications (changing them from here would lose the one on the day, see `on_the_day`)
        let list = orig.as_ref().map_or(vec![popup(WEEK_BEFORE), popup(DAY_BEFORE), popup(ON_THE_DAY)], |o| o.reminders.clone());
        ui.horizontal_top(|ui| {
            ic(ui, icon::BELL);
            ui.vertical(|ui| {
                ui.add_space(6.0);
                if list.is_empty() {
                    ui.label("No notifications");
                }
                for r in &list {
                    let only_here = if orig.is_none() && r.minutes < 0 { " (only on this PC)" } else { "" };
                    let row = ui.label(format!("{}{only_here}", describe_reminder(r, true, h24)));
                    if !only_here.is_empty() {
                        row.on_hover_text("Google doesn't let other apps set this one. For your phone you can add it in Google Calendar.");
                    }
                }
                if let Some(link) = orig.as_ref().and_then(|o| o.link.as_ref()) {
                    if ui.link(RichText::new("Change them in Google Calendar").size(12.0)).clicked() {
                        let _ = open_web(link);
                    }
                }
            });
        });

        // ---- color
        ui.horizontal(|ui| {
            ic(ui, icon::TAG);
            self.color_combo(ui, ed);
        });
    }
}
