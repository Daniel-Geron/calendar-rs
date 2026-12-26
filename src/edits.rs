//! What a change to an event means for Google: the requests that make it, and those that take it
//! back (for Undo, and for when only some of them worked). Only what's different is sent, so
//! whatever was changed elsewhere meanwhile stays.

use crate::api::{self, Api, merge_event, parse_event, parse_time_value, status_of, time_json_tz};
use crate::birthdays;
use crate::editor::{master_lines, strip_nulls};
use crate::model::*;
use crate::recur::{self, Place, Rule};
use crate::remind;
use chrono::{DateTime, Duration, Local, NaiveDate};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What this needs from Google Calendar (tests use a pretend one).
pub trait Google {
    fn get(&self, cal: &str, id: &str) -> Result<Value, String>;
    fn insert(&self, cal: &str, body: &Value) -> Result<Event, String>;
    fn patch(&self, cal: &str, id: &str, body: &Value) -> Result<Event, String>;
    fn delete(&self, cal: &str, id: &str) -> Result<(), String>;
    fn move_to(&self, cal: &str, id: &str, to: &str) -> Result<Event, String>;
    /// What's in a calendar: ids by `iCalUID`.
    fn uids(&self, cal: &str) -> Result<HashMap<String, String>, String>;
    /// Adds an event from elsewhere (`body` has its `iCalUID`), and gives its id here.
    fn import(&self, cal: &str, body: &Value) -> Result<String, String>;
}

impl Google for Api {
    fn get(&self, cal: &str, id: &str) -> Result<Value, String> {
        self.get_raw(cal, id)
    }
    fn insert(&self, cal: &str, body: &Value) -> Result<Event, String> {
        Api::insert(self, cal, body)
    }
    fn patch(&self, cal: &str, id: &str, body: &Value) -> Result<Event, String> {
        Api::patch(self, cal, id, body)
    }
    fn delete(&self, cal: &str, id: &str) -> Result<(), String> {
        Api::delete(self, cal, id)
    }
    fn move_to(&self, cal: &str, id: &str, to: &str) -> Result<Event, String> {
        Api::move_to(self, cal, id, to)
    }
    fn uids(&self, cal: &str) -> Result<HashMap<String, String>, String> {
        Api::uids(self, cal)
    }
    fn import(&self, cal: &str, body: &Value) -> Result<String, String> {
        Api::import(self, cal, body)
    }
}

/// An id for a new event. It's made here, so the event can be changed (or taken back) before
/// Google has it, and sending it twice doesn't make two.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    // (Google allows 0-9 and a-v)
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    This,
    Following,
    All,
}

/// Changes to a guest list. They're made to the list as it is when they get there: someone may
/// have answered meanwhile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guests {
    pub add: Vec<Value>,
    pub remove: Vec<String>,
    /// Who doesn't have to come (true), or does.
    pub optional: Vec<(String, bool)>,
}

fn guest(a: &Attendee) -> Value {
    let mut v = json!({ "email": a.email });
    if a.optional {
        v["optional"] = json!(true);
    }
    if a.status != "needsAction" && !a.status.is_empty() {
        v["responseStatus"] = json!(a.status);
    }
    v
}

impl Guests {
    /// What's different between two lists, and the way back.
    fn between(old: &[Attendee], new: &[Attendee]) -> Option<(Guests, Guests)> {
        let find = |l: &[Attendee], a: &Attendee| l.iter().find(|x| x.email.eq_ignore_ascii_case(&a.email)).cloned();
        let one_way = |old: &[Attendee], new: &[Attendee]| Guests {
            add: new.iter().filter(|a| find(old, a).is_none()).map(guest).collect(),
            remove: old.iter().filter(|a| find(new, a).is_none()).map(|a| a.email.clone()).collect(),
            optional: new.iter().filter(|a| find(old, a).is_some_and(|o| o.optional != a.optional)).map(|a| (a.email.clone(), a.optional)).collect(),
        };
        let there = one_way(old, new);
        (there != Guests::default()).then(|| (there, one_way(new, old)))
    }

    fn apply(&self, now: &Value) -> Value {
        let is = |v: &Value, email: &str| v["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email));
        let mut list = now.as_array().cloned().unwrap_or_default();
        list.retain(|g| !self.remove.iter().any(|e| is(g, e)));
        for g in &mut list {
            if let Some((_, optional)) = self.optional.iter().find(|(e, _)| is(g, e)) {
                g["optional"] = json!(optional);
            }
        }
        for g in &self.add {
            if !list.iter().any(|x| is(x, g["email"].as_str().unwrap_or_default())) {
                list.push(g.clone());
            }
        }
        json!(list)
    }
}

/// One request.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Insert { cal: String, body: Value },
    Patch { cal: String, id: String, body: Value, guests: Option<Guests> },
    Delete { cal: String, id: String },
    /// Brings back a deleted event. `body` makes a new one if Google has forgotten it.
    Restore { cal: String, id: String, body: Value },
    /// To another calendar.
    Move { cal: String, id: String, to: String },
}

/// A step, and the one that takes it back.
pub type Both = (Step, Step);

impl Step {
    /// Does it. Doing it again (because the answer got lost) changes nothing.
    pub fn run(&self, g: &impl Google) -> Result<Option<Event>, String> {
        match self {
            Step::Insert { cal, body } => {
                let insert = |body: &Value| match g.insert(cal, body) {
                    // it arrived the first time
                    Err(e) if status_of(&e) == 409 => g.get(cal, body["id"].as_str().unwrap_or_default()).map(|v| parse_event(cal, v)),
                    r => r.map(Some),
                };
                insert(body).or_else(|e| {
                    let too_much = match status_of(&e) {
                        // (some kinds of video calls can't be taken over by another event)
                        400 if body["conferenceData"].is_object() && body["conferenceData"]["createRequest"].is_null() => Some("conferenceData"),
                        // (Google says that birthdays take nothing but a few things, and an id isn't one of them)
                        400 | 403 if birthdays::is(body) => Some("id"),
                        _ => None,
                    };
                    let Some(k) = too_much else { return Err(e) };
                    let mut body = body.clone();
                    body.as_object_mut().map(|o| o.remove(k));
                    insert(&body).map_err(|again| if api::can_wait(&again) { again } else { e })
                })
            }
            Step::Patch { cal, id, body, guests } => {
                let mut body = body.clone();
                if let Some(x) = guests {
                    body["attendees"] = x.apply(&g.get(cal, id)?["attendees"]);
                }
                g.patch(cal, id, &body).map(Some)
            }
            Step::Delete { cal, id } => g.delete(cal, id).map(|_| None),
            Step::Restore { cal, id, body } => match g.patch(cal, id, &json!({ "status": "confirmed" })) {
                Err(e) if matches!(status_of(&e), 400 | 403 | 404 | 410) => Step::Insert { cal: cal.clone(), body: body.clone() }.run(g),
                r => r.map(Some),
            },
            Step::Move { cal, id, to } => match g.move_to(cal, id, to) {
                // (it may be there already)
                Err(e) if status_of(&e) == 404 => g.get(to, id).map(|v| parse_event(to, v)).map_err(|_| e),
                r => r.map(Some),
            },
        }
    }
}

/// How to take a change back, once it's been made.
pub type Later = Arc<Mutex<Vec<Step>>>;

/// What goes away when it's taken back.
pub fn made(back: &Later) -> Vec<EvKey> {
    let steps = back.lock().unwrap_or_else(|e| e.into_inner());
    let key = |s: &Step| if let Step::Delete { cal, id } = s { Some((cal.clone(), id.clone())) } else { None };
    steps.iter().filter_map(key).collect()
}

#[derive(Clone, Debug)]
pub enum Work {
    /// These, one after the other.
    Steps(Vec<Both>),
    /// Whatever it takes to change a series (`scope`: not only this one).
    Series { ev: Box<Event>, edit: Edit, scope: Scope, new_id: String, tz: Option<String> },
    /// Takes a change back.
    Back(Later),
}

/// A change on its way to Google. When the connection breaks off, it goes on where it was.
pub struct Job {
    work: Work,
    /// The steps, and how many are done.
    steps: Mutex<(Option<Vec<Both>>, usize)>,
    back: Later,
}

impl Job {
    pub fn new(work: Work) -> Job {
        Job { work, steps: Mutex::default(), back: Later::default() }
    }

    /// Filled in when it's done.
    pub fn back(&self) -> Later {
        self.back.clone()
    }

    pub fn run(&self, g: &impl Google) -> Result<Option<Event>, String> {
        let mut state = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        let (steps, n) = &mut *state;
        if steps.is_none() {
            *steps = Some(match &self.work {
                Work::Steps(v) => v.clone(),
                Work::Series { ev, edit, scope, new_id, tz } => {
                    let sid = ev.recurring_event_id.as_deref().ok_or("Not a repeating event")?;
                    series(&g.get(&ev.cal_id, sid)?, ev, edit, *scope, new_id, tz.as_deref())?
                }
                Work::Back(later) => later.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| (s.clone(), s.clone())).collect(),
            });
        }
        let steps = steps.get_or_insert_default();
        let undoing = matches!(self.work, Work::Back(_));
        let mut answer = None;
        // (the answer about a series isn't about anything on screen)
        let repeats = |s: &Step| matches!(s, Step::Insert { body, .. } | Step::Patch { body, .. } if body["recurrence"].as_array().is_some_and(|r| !r.is_empty()));
        let one = matches!(&self.work, Work::Steps(v) if !v.iter().any(|(s, _)| repeats(s)));
        while let Some((step, back)) = steps.get_mut(*n) {
            match step.run(g) {
                Ok(e) => {
                    // (it may have got another id there)
                    if let (Step::Insert { .. }, Step::Delete { id, .. }, Some(e)) = (&*step, back, &e) {
                        *id = e.id.clone();
                    }
                    answer = e.or(answer);
                    *n += 1;
                }
                Err(e) if api::can_wait(&e) => return Err(e),
                Err(e) => {
                    // all of it or nothing
                    if !undoing {
                        steps[..*n].iter().rev().for_each(|(_, back)| _ = back.run(g));
                    }
                    return Err(e);
                }
            }
        }
        if !undoing {
            *self.back.lock().unwrap_or_else(|e| e.into_inner()) = steps.iter().rev().map(|(_, back)| back.clone()).collect();
        }
        Ok(answer.filter(|_| one))
    }
}

// ---------------------------------------------------------------------------
// What's different

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Times {
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
}

impl Times {
    pub fn of(ev: &Event) -> Times {
        Times { start: ev.start, end: ev.end, all_day: ev.all_day }
    }

    /// As long as this, from there on. (Whole days are counted, not their hours: there are 23 or
    /// 25 when the clocks change.)
    fn from(&self, start: DateTime<Local>) -> Times {
        let days = self.end.date_naive() - self.start.date_naive();
        let end = if self.all_day { local_midnight(start.date_naive() + days) } else { start + (self.end - self.start) };
        Times { start, end, all_day: self.all_day }
    }

    fn put(&self, body: &mut Map<String, Value>, tz: Option<&str>) {
        body.insert("start".into(), time_json_tz(self.all_day, &self.start, tz));
        body.insert("end".into(), time_json_tz(self.all_day, &self.end, tz));
    }
}

/// What's different about an event (or a series).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    /// Fields the way Google has them, and what they were.
    pub body: Map<String, Value>,
    pub was: Map<String, Value>,
    pub guests: Option<(Guests, Guests)>,
    /// Your answer to an invitation: who you are, the new one, the old one.
    pub answer: Option<[String; 3]>,
    pub times: Option<Times>,
    /// How it repeats now (nothing in it: not any more).
    pub rule: Option<Vec<String>>,
    /// It goes to this calendar.
    pub to: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Delete,
    Change(Box<Change>),
}

/// An event's fields the way Google has them (without its times, guests and repeat).
fn fields(e: &Event) -> Map<String, Value> {
    let v = json!({
        "summary": e.title,
        "location": e.location,
        "description": e.description,
        "colorId": e.color_id,
        "reminders": api::reminders_json(e.use_default_reminders, &e.reminders),
        "transparency": if e.transparent { "transparent" } else { "opaque" },
        "visibility": if e.visibility.is_empty() { "default" } else { &e.visibility },
        "guestsCanModify": e.guests_can_modify,
        "guestsCanInviteOthers": e.guests_can_invite,
        "guestsCanSeeOtherGuests": e.guests_can_see,
        "attachments": api::attachments_json(&e.attachments),
        // (null takes it off the event)
        "extendedProperties": { "private": { remind::AT_END: e.notify_end.then_some("1") } },
    });
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

impl Change {
    /// What changed from `old` to `new`.
    pub fn between(old: &Event, new: &Event) -> Change {
        let (mut body, mut was) = (fields(new), fields(old));
        let same: Vec<String> = body.iter().filter(|(k, v)| was.get(*k) == Some(v)).map(|(k, _)| k.clone()).collect();
        for k in same {
            body.remove(&k);
            was.remove(&k);
        }
        Change {
            body,
            was,
            guests: Guests::between(&old.attendees, &new.attendees),
            times: (Times::of(old) != Times::of(new)).then(|| Times::of(new)),
            to: (old.cal_id != new.cal_id).then(|| new.cal_id.clone()),
            ..Default::default()
        }
    }

    pub fn field(name: &str, new: Value, old: Value) -> Change {
        Change { body: Map::from_iter([(name.to_string(), new)]), was: Map::from_iter([(name.to_string(), old)]), ..Default::default() }
    }

    pub fn is_empty(&self) -> bool {
        *self == Change::default()
    }

    /// The event with this change.
    pub fn to(&self, e: &Event) -> Event {
        let mut e = e.clone();
        self.show(&mut e);
        if let Some(t) = self.times {
            (e.start, e.end, e.all_day) = (t.start, t.end, t.all_day);
        }
        if let Some(cal) = &self.to {
            e.cal_id = cal.clone();
        }
        e
    }

    /// Shows it in an event on screen (all but the times, the repeat and the calendar).
    pub fn show(&self, e: &mut Event) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        for (k, v) in &self.body {
            match k.as_str() {
                "summary" => e.title = text(v),
                "location" => e.location = text(v),
                "description" => e.description = text(v),
                "colorId" => e.color_id = v.as_str().map(String::from),
                "reminders" => {
                    e.use_default_reminders = v["useDefault"].as_bool().unwrap_or(true);
                    e.reminders = api::parse_reminders(&v["overrides"]);
                }
                "transparency" => e.transparent = v.as_str() == Some("transparent"),
                "visibility" => e.visibility = text(v),
                "guestsCanModify" => e.guests_can_modify = v.as_bool().unwrap_or(false),
                "guestsCanInviteOthers" => e.guests_can_invite = v.as_bool().unwrap_or(true),
                "guestsCanSeeOtherGuests" => e.guests_can_see = v.as_bool().unwrap_or(true),
                "attachments" => e.attachments = api::parse_attachments(v),
                "extendedProperties" => e.notify_end = v["private"][remind::AT_END].as_str() == Some("1"),
                "conferenceData" if v.is_null() => e.meet = None,
                _ => {}
            }
        }
        if let Some((g, _)) = &self.guests {
            e.attendees.retain(|a| !g.remove.iter().any(|x| x.eq_ignore_ascii_case(&a.email)));
            for a in &mut e.attendees {
                if let Some((_, optional)) = g.optional.iter().find(|x| x.0.eq_ignore_ascii_case(&a.email)) {
                    a.optional = *optional;
                }
            }
            e.attendees.extend(api::parse_attendees(&json!(g.add)));
        }
        if let Some([me, new, _]) = &self.answer {
            e.attendees.iter_mut().filter(|a| a.is_self || a.email.eq_ignore_ascii_case(me)).for_each(|a| a.status = new.clone());
        }
    }

    fn patches(&self, cal: &str, id: &str, body: Map<String, Value>, was: Map<String, Value>) -> Vec<Both> {
        let patch = |body: Value, guests| Step::Patch { cal: cal.into(), id: id.into(), body, guests };
        let mut out = vec![];
        if !body.is_empty() || self.guests.is_some() {
            let (go, back) = self.guests.clone().unzip();
            out.push((patch(Value::Object(body), go), patch(Value::Object(was), back)));
        }
        if let Some([me, new, old]) = &self.answer {
            // (Google leaves the other guests alone)
            let answer = |s: &str| json!({ "attendeesOmitted": true, "attendees": [{ "email": me, "responseStatus": s }] });
            out.push((patch(answer(new), None), patch(answer(old), None)));
        }
        out
    }

    /// The steps for one event, or one occurrence of a series. `tz`: its calendar's time zone.
    pub fn steps(&self, ev: &Event, tz: Option<&str>) -> Vec<Both> {
        let mut out = vec![];
        let home = self.to.as_deref().unwrap_or(&ev.cal_id);
        if home != ev.cal_id && ev.recurring() {
            // (a single one can't leave its series: another one like it, there)
            let mut body = api::event_body(&self.to(ev));
            body["id"] = json!(new_id());
            if let Some(call) = self.body.get("conferenceData").filter(|c| c.is_object()) {
                body["conferenceData"] = call.clone();
            }
            return vec![adding(home, body), deleting(ev)];
        }
        if home != ev.cal_id {
            out.push(moving(&ev.cal_id, &ev.id, home));
        }
        let (mut body, mut was) = (self.body.clone(), self.was.clone());
        let mut times = self.times;
        if let Some(lines) = self.rule.as_ref().filter(|l| !l.is_empty()) {
            // from now on it repeats: that needs a time zone
            let t = times.unwrap_or(Times::of(ev));
            let t = on(&t, first_day(lines, t.start.date_naive()));
            t.put(&mut body, tz);
            Times::of(ev).put(&mut was, None);
            body.insert("recurrence".into(), json!(lines_there(lines, &t, tz)));
            was.insert("recurrence".into(), json!([]));
            times = None;
        }
        if let Some(t) = times {
            t.put(&mut body, None);
            Times::of(ev).put(&mut was, None);
        }
        out.extend(self.patches(home, &ev.id, body, was));
        out
    }
}

fn moving(cal: &str, id: &str, to: &str) -> Both {
    let go = |a: &str, b: &str| Step::Move { cal: a.into(), id: id.into(), to: b.into() };
    (go(cal, to), go(to, cal))
}

/// A new event. `body` has its id.
pub fn adding(cal: &str, body: Value) -> Both {
    let id = body["id"].as_str().unwrap_or_default().to_string();
    (Step::Insert { cal: cal.into(), body }, Step::Delete { cal: cal.into(), id })
}

pub fn deleting(ev: &Event) -> Both {
    let mut body = api::event_body(ev);
    body["id"] = json!(new_id());
    (Step::Delete { cal: ev.cal_id.clone(), id: ev.id.clone() }, Step::Restore { cal: ev.cal_id.clone(), id: ev.id.clone(), body })
}

/// An event as JSON, near enough to what Google has (for what's shown here meanwhile).
pub fn raw(e: &Event) -> Value {
    let mut v = api::event_body(e);
    let guest = |a: &Attendee| json!({ "email": a.email, "displayName": a.name, "responseStatus": a.status, "self": a.is_self, "organizer": a.organizer, "optional": a.optional });
    if !e.attendees.is_empty() {
        v["attendees"] = e.attendees.iter().map(guest).collect();
    }
    (v["id"], v["htmlLink"], v["hangoutLink"]) = (json!(e.id), json!(e.link), json!(e.meet));
    v["organizer"] = json!({ "displayName": e.organizer, "self": e.self_organizer });
    v
}

/// The first day of a series with this rule that is to start on `d`.
pub fn first_day(lines: &[String], d: NaiveDate) -> NaiveDate {
    rule_of(lines, &Place::Here).map_or(d, |r| r.first_from(d))
}

/// Rule lines about days here, for a series in another time zone: Tuesdays at 6:00 here are
/// Mondays in New York.
pub fn lines_there(lines: &[String], t: &Times, tz: Option<&str>) -> Vec<String> {
    let place = place(t, tz);
    let (here, there) = (t.start.date_naive(), place.clock(t.start.to_utc()).date());
    let line = |l: &String| {
        let moved = Rule::parse(l).filter(|_| here != there).and_then(|r| recur::moved(&r, here, here, there));
        moved.map_or_else(|| l.clone(), |m| m.rule.to_rrule_in(t.all_day, &place))
    };
    lines.iter().map(line).collect()
}

/// How a series repeats, in days here. None if it doesn't, or if that's more than can be shown
/// here.
pub fn rule_here(master: &Value) -> Option<Rule> {
    let s = Series::read(master, None).ok()?;
    let place = s.place();
    let (there, here) = (place.clock(s.times.start.to_utc()).date(), s.times.start.date_naive());
    let r = rule_of(&s.lines, &place).filter(|r| r.understood())?.usual(there);
    Some(recur::moved(&r, there, there, here).map_or(r, |m| m.rule))
}

fn rule_of(lines: &[String], place: &Place) -> Option<Rule> {
    lines.iter().find(|l| l.starts_with("RRULE:")).and_then(|l| Rule::parse_in(l, place))
}

/// The same times on another day.
pub fn on(t: &Times, day: NaiveDate) -> Times {
    let by = day - t.start.date_naive();
    let go = |x: &DateTime<Local>| if t.all_day { local_midnight(x.date_naive() + by) } else { local_at(x.date_naive() + by, minute_of_day(x) as i64) };
    if by.is_zero() { *t } else { Times { start: go(&t.start), end: go(&t.end), all_day: t.all_day } }
}

// ---------------------------------------------------------------------------
// Series

/// The parts of a series that make it repeat.
struct Series {
    lines: Vec<String>,
    times: Times,
    tz: Option<String>,
}

impl Series {
    fn read(master: &Value, cal_tz: Option<&str>) -> Result<Series, String> {
        let (start, all_day) = parse_time_value(&master["start"]).ok_or("Couldn't read the series")?;
        let end = parse_time_value(&master["end"]).map_or(start, |x| x.0);
        let tz = master["start"]["timeZone"].as_str().or(cal_tz).map(String::from);
        Ok(Series { lines: master_lines(master), times: Times { start, end, all_day }, tz })
    }

    fn place(&self) -> Place {
        place(&self.times, self.tz.as_deref())
    }

    /// The same series, with its occurrence at `orig` being at `t` (and `rule`, if it's changed).
    fn moved(&self, orig: DateTime<Local>, t: &Times, rule: Option<&Vec<String>>) -> Result<Series, String> {
        let (was, is) = (self.place(), place(t, self.tz.as_deref()));
        let rule = rule.map(|r| lines_there(r, t, self.tz.as_deref()));
        let rule = rule.as_ref();
        let start = was.clock(self.times.start.to_utc()).date();
        let (from, to) = (was.clock(orig.to_utc()).date(), is.clock(t.start.to_utc()).date());
        let clock = is.clock(t.start.to_utc()).time();
        // (20:00 to 3:00 is an hour more or less in the night the clocks change, but only then)
        let mut like = *t;
        if !t.all_day && t.end - t.start != self.times.end - self.times.start {
            like.end = t.start + (is.clock(t.end.to_utc()) - is.clock(t.start.to_utc())).max(Duration::zero());
        }
        let put = |d: NaiveDate| like.from(if t.all_day { local_midnight(d) } else { is.moment(d.and_time(clock)).with_timezone(&Local) });
        let moved = rule_of(&self.lines, &was).and_then(|r| recur::moved(&r, start, from, to));
        if moved.is_none() && from != to && rule.is_none() {
            return Err("This repeats in a way that can't be moved to another day from here. Try \"Only this event\", or Google Calendar on the web.".into());
        }
        let day = |d: NaiveDate| moved.as_ref().map_or(d, |m| m.date(d));
        let same_clock = self.times.all_day == t.all_day && (t.all_day || was.clock(self.times.start.to_utc()).time() == clock);
        let lines: Vec<String> = rule
            .unwrap_or(&self.lines)
            .iter()
            .map(|l| match &moved {
                _ if l.starts_with("RRULE:") && rule.is_some() => l.clone(), // (chosen for the new day)
                Some(m) if l.starts_with("RRULE:") && (from != to || self.times.all_day != t.all_day) => m.rule.to_rrule_in(t.all_day, &is),
                _ if l.starts_with("RRULE:") && self.times.all_day != t.all_day => redo_until(l, &was, &is, t.all_day),
                // left-out days have the time in them, too
                _ if l.starts_with("RRULE:") || (from == to && same_clock) => l.clone(),
                _ => recur::redate(l, &was, (!t.all_day).then_some((clock, &is)), day),
            })
            .collect();
        let first = moved.as_ref().map_or(start + (to - from), |m| m.start);
        let first = if rule.is_some() { rule_of(&lines, &is).map_or(first, |r| r.first_with(to, first)) } else { first };
        Ok(Series { lines, times: put(first), tz: self.tz.clone() })
    }

    fn put(&self, body: &mut Map<String, Value>) {
        self.times.put(body, self.tz.as_deref());
        body.insert("recurrence".into(), json!(self.lines));
    }
}

fn place(t: &Times, tz: Option<&str>) -> Place {
    if t.all_day { Place::Here } else { Place::of(tz) }
}

/// An end date of a rule we don't know everything about, for all-day events or the other way.
fn redo_until(line: &str, was: &Place, is: &Place, all_day: bool) -> String {
    let until = |v: &str| recur::dates_of(&format!("X:{v}"), was).first().map(|d| format!("UNTIL={}", is.end_of(*d, all_day)));
    let parts: Vec<String> = line.split(';').map(|p| p.strip_prefix("UNTIL=").and_then(until).unwrap_or_else(|| p.into())).collect();
    parts.join(";")
}

/// The steps that change a series, or one occurrence and the ones after it.
pub fn series(master: &Value, ev: &Event, edit: &Edit, scope: Scope, new_id: &str, cal_tz: Option<&str>) -> Result<Vec<Both>, String> {
    let cal = ev.cal_id.as_str();
    let sid = ev.recurring_event_id.as_deref().ok_or("Not a repeating event")?;
    if scope == Scope::This {
        return Ok(match edit {
            Edit::Delete => vec![deleting(ev)],
            Edit::Change(c) => c.steps(ev, cal_tz),
        });
    }
    let s = Series::read(master, cal_tz)?;
    let place = s.place();
    let day = |t: &DateTime<Local>| place.clock(t.to_utc()).date();
    let orig = ev.orig_start.unwrap_or(ev.start);
    let (first, here) = (day(&s.times.start), day(&orig));

    if scope == Scope::All || here <= first {
        let c = match edit {
            Edit::Delete => {
                let mut again = fresh(master);
                again["id"] = json!(new_id);
                return Ok(vec![(Step::Delete { cal: cal.into(), id: sid.into() }, Step::Restore { cal: cal.into(), id: sid.into(), body: again })]);
            }
            Edit::Change(c) => c,
        };
        if let Some(t) = c.times.filter(|_| birthdays::is(master)) {
            return birthdays::to_day(cal, sid, master, c, t.start.date_naive(), new_id);
        }
        let mut out = vec![];
        let home = c.to.as_deref().unwrap_or(cal);
        if home != cal {
            out.push(moving(cal, sid, home));
        }
        let mut body = c.body.clone();
        // what the series had, which may not be what this occurrence had
        let mut was: Map<String, Value> = body.keys().map(|k| (k.clone(), old_value(master, k, &body[k]))).collect();
        if c.times.is_some() || c.rule.is_some() {
            let t = c.times.unwrap_or(s.times.from(orig));
            if c.rule.as_ref().is_some_and(|r| r.is_empty()) {
                // only this one is left
                t.put(&mut body, s.tz.as_deref());
                body.insert("recurrence".into(), json!([]));
            } else {
                s.moved(orig, &t, c.rule.as_ref())?.put(&mut body);
            }
            s.put(&mut was);
        }
        out.extend(c.patches(home, sid, body, was));
        return Ok(out);
    }

    // The old series ends the day before.
    let patch = |lines: &[String]| Step::Patch { cal: cal.into(), id: sid.into(), body: json!({ "recurrence": lines }), guests: None };
    let cut = (patch(&recur::truncate(&s.lines, here, s.times.all_day, &place)), patch(&s.lines));
    let c = match edit {
        Edit::Delete => return Ok(vec![cut]),
        Edit::Change(c) => c,
    };
    // A new one starts here. (First of all: if that doesn't work, nothing is lost.)
    let home = c.to.as_deref().unwrap_or(cal);
    let rest = Series { lines: recur::rest_of(&s.lines, first, here), times: s.times.from(orig), tz: s.tz.clone() };
    let t = c.times.unwrap_or(rest.times);
    let mut body = fresh(master);
    merge_event(&mut body, &Value::Object(c.body.clone()));
    if let Some((g, _)) = &c.guests {
        body["attendees"] = g.apply(&body["attendees"]);
    }
    if c.rule.as_ref().is_some_and(|r| r.is_empty()) {
        // just the one
        let mut m = Map::new();
        t.put(&mut m, s.tz.as_deref());
        m.into_iter().for_each(|(k, v)| body[k] = v);
        body.as_object_mut().map(|o| o.remove("recurrence"));
    } else {
        // "13 times" is about all of them: fewer are left
        let rule = c.rule.clone().map(|mut rule| {
            if let (Some(n), Some(left)) = (count_of(&s.lines), count_of(&rest.lines)) {
                rule.iter_mut().filter(|l| l.starts_with("RRULE:")).for_each(|l| *l = l.split(';').map(|p| if p == n { left } else { p }).collect::<Vec<_>>().join(";"));
            }
            rule
        });
        let mut m = Map::new();
        rest.moved(orig, &t, rule.as_ref())?.put(&mut m);
        m.into_iter().for_each(|(k, v)| body[k] = v);
    }
    body["id"] = json!(new_id);
    Ok(vec![adding(home, strip_nulls(body)), cut])
}

/// "COUNT=13"
fn count_of(lines: &[String]) -> Option<&str> {
    lines.iter().find_map(|l| l.strip_prefix("RRULE:")?.split(';').find(|p| p.starts_with("COUNT=")))
}

/// What a series had there, to put it back.
fn old_value(master: &Value, key: &str, new: &Value) -> Value {
    if key != "extendedProperties" {
        return match key {
            // (a new video call is taken away again; one that was removed gets a new link)
            "conferenceData" if new.is_null() => meet_request(),
            "conferenceData" => Value::Null,
            _ => master[key].clone(),
        };
    }
    let private = new["private"].as_object().into_iter().flatten().map(|(k, _)| (k.clone(), master[key]["private"][k].clone()));
    json!({ "private": Map::from_iter(private) })
}

/// Asks Google for a Meet link.
pub fn meet_request() -> Value {
    json!({ "createRequest": { "requestId": new_id(), "conferenceSolutionKey": { "type": "hangoutsMeet" } } })
}

/// An event's JSON without what belongs to that very event: what a new one like it needs.
fn fresh(master: &Value) -> Value {
    if birthdays::is(master) {
        return birthdays::like(master);
    }
    let mut v = master.clone();
    if let Some(o) = v.as_object_mut() {
        for k in ["id", "iCalUID", "etag", "htmlLink", "created", "updated", "sequence", "recurringEventId", "originalStartTime", "hangoutLink", "creator", "organizer", "kind", "status"] {
            o.remove(k);
        }
        // the same Meet link can be on both (other kinds of calls can't be taken along)
        let meet = o.get("conferenceData").is_some_and(|c| c["conferenceSolution"]["key"]["type"].as_str() == Some("hangoutsMeet") && c["conferenceId"].is_string());
        if !meet {
            o.remove("conferenceData");
        }
    }
    v
}

/// A series' occurrences from one day to another, the way Google will have them (also their
/// ids). None if its rule is more than we can work out.
pub fn occurrences(cal: &str, master: &Value, from: NaiveDate, to: NaiveDate) -> Option<Vec<Event>> {
    let base = parse_event(cal, master.clone())?;
    let s = Series::read(master, None).ok()?;
    let place = s.place();
    let rule = rule_of(&s.lines, &place).filter(|r| r.understood())?;
    let start = place.clock(s.times.start.to_utc());
    let skip: Vec<NaiveDate> = s.lines.iter().filter(|l| l.starts_with("EXDATE")).flat_map(|l| recur::dates_of(l, &place)).collect();
    let list = rule.occurrences(start.date(), from, to).into_iter().filter(|d| !skip.contains(d)).map(|d| {
        let mut e = base.clone();
        let (at, stamp) = if s.times.all_day {
            (local_midnight(d), d.format("%Y%m%d").to_string())
        } else {
            let t = place.moment(d.and_time(start.time()));
            (t.with_timezone(&Local), t.format("%Y%m%dT%H%M%SZ").to_string())
        };
        let t = s.times.from(at);
        (e.start, e.end) = (t.start, t.end);
        e.orig_start = Some(e.start);
        e.recurring_event_id = Some(base.id.clone());
        e.id = format!("{}_{stamp}", base.id);
        e
    });
    Some(list.collect())
}

/// The series there are after a change to one (`key`): their calendars, ids and JSON.
pub fn after(key: &EvKey, master: &Value, steps: &[Both]) -> Vec<(EvKey, Value)> {
    let mut now = vec![(key.clone(), master.clone())];
    for (s, _) in steps {
        match s {
            Step::Insert { cal, body } => now.push(((cal.clone(), body["id"].as_str().unwrap_or_default().into()), body.clone())),
            Step::Move { id, to, .. } => now.iter_mut().filter(|x| x.0.1 == *id).for_each(|x| x.0.0 = to.clone()),
            Step::Delete { id, .. } => now.retain(|x| x.0.1 != *id),
            Step::Patch { id, body, guests, .. } => {
                for (_, v) in now.iter_mut().filter(|x| x.0.1 == *id) {
                    merge_event(v, body);
                    if let Some(g) = guests {
                        v["attendees"] = g.apply(&v["attendees"]);
                    }
                }
            }
            Step::Restore { .. } => {}
        }
    }
    now
}

/// What to show for a series: its occurrences, or the one event if it doesn't repeat any more.
/// None if that's hard to tell.
pub fn preview((cal, id): &EvKey, series: &Value, from: NaiveDate, to: NaiveDate) -> Option<Vec<Event>> {
    let mut v = series.clone();
    v["id"] = json!(id);
    if master_lines(&v).is_empty() {
        return parse_event(cal, v).map(|e| vec![e]);
    }
    occurrences(cal, &v, from, to)
}
