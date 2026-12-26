//! Tests of changes to events (`edits.rs`): a pretend Google Calendar gets them, about as strict as
//! the real one, and what comes out has to be what was asked for, what the screen shows, and what
//! was there before once it's undone.

use crate::api::{parse_event, status_of, time_json_tz};
use crate::app::Action;
use crate::birthdays::{self, BIRTHDAYS_CAL};
use crate::edits::{self, Both, Change, Edit, Google, Job, Scope, Step, Times, Work, adding, after, deleting, occurrences, preview, series};
use crate::editor::{master_lines, strip_nulls};
use crate::model::*;
use crate::recur::{Place, Rule, nth_in_month, presets};
use crate::tasks::TASKS_CAL;
use crate::uitest::Rig;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, Utc, Weekday};
use serde_json::{Value, json};
use egui::Rect;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const ME: &str = "me@example.com";
const HOME: &str = "Asia/Jerusalem";

/// What goes wrong with a request.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trouble {
    No,
    /// It's turned down with this status.
    Refused(u16),
    /// It doesn't get there.
    Offline,
    /// It gets there, but its answer doesn't come back.
    Lost,
}

pub type Events = BTreeMap<(String, String), Value>;

/// A pretend Google Calendar: its events as JSON, by calendar and id. (Deleted ones stay,
/// "cancelled", like there.)
pub struct Pretend {
    pub events: Mutex<Events>,
    /// What it was asked to change.
    pub log: Mutex<Vec<String>>,
    /// What time it is there.
    pub now: Mutex<DateTime<Utc>>,
    /// It takes a birthday only without an id, and doesn't bring a deleted one back. (Google doesn't
    /// say whether it does.)
    pub strict: AtomicBool,
    trouble: Box<dyn Fn(usize, &str) -> Trouble + Send + Sync>,
}

fn no(status: u16, why: &str) -> String {
    format!("Google Calendar error {status}: {why}")
}

pub fn key(cal: &str, id: &str) -> (String, String) {
    (cal.into(), id.into())
}

/// Changes JSON the way PATCH does: part by part, null takes something away, lists as a whole.
fn merge(to: &mut Value, change: &Value) {
    let Value::Object(c) = change else {
        *to = change.clone();
        return;
    };
    if !to.is_object() {
        *to = json!({});
    }
    for (k, v) in c {
        if v.is_null() {
            to.as_object_mut().unwrap().remove(k);
        } else {
            merge(&mut to[k], v);
        }
    }
}

pub fn gone(v: &Value) -> bool {
    v["status"] == "cancelled"
}

/// Birthdays are in the main calendar there.
fn at_home(cal: &str) -> &str {
    if cal == BIRTHDAYS_CAL { ME } else { cal }
}

/// The event as it's shown here, in a calendar of this app.
fn here(cal: &str, v: &Value) -> Option<Event> {
    parse_event(if birthdays::is(v) { BIRTHDAYS_CAL } else { cal }, v.clone())
}

/// What Google says about birthdays: one whole day, every year, and nothing else of their own.
/// (These are the words of its documentation, which leaves out what happens to an id.)
fn birthday(cal: &str, v: &Value) -> Result<(), String> {
    let oops = |why: &str| Err(no(400, &format!("Invalid birthday: {why}")));
    let date = |k: &str| v[k]["date"].as_str().and_then(|s| s.parse::<NaiveDate>().ok());
    let (Some(s), Some(e)) = (date("start"), date("end")) else { return oops("not a whole day") };
    let rule = if (s.month(), s.day()) == (2, 29) { "RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=-1" } else { "RRULE:FREQ=YEARLY" };
    match () {
        _ if cal != ME => oops("not in the main calendar"),
        _ if e != s + Duration::days(1) => oops("more than a day"),
        _ if v["recurrence"] != json!([rule]) => oops("it isn't on that day every year"),
        _ if v["visibility"] != "private" || v["transparency"] != "transparent" => oops("not private and free"),
        _ => Ok(()),
    }
}

/// Whether there's nothing in it but these.
fn only(v: &Value, keys: &[&str]) -> Result<(), String> {
    match v.as_object().unwrap().keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(no(400, &format!("A birthday can't have this property: {k}"))),
        None => Ok(()),
    }
}

/// What Google says about an event that makes no sense.
fn check(v: &Value) -> Result<(), String> {
    let kind = |k: &str| (v[k]["date"].is_string(), v[k]["dateTime"].is_string());
    if kind("start") != kind("end") || kind("start").0 == kind("start").1 {
        return Err(no(400, "Invalid start or end time"));
    }
    let e = parse_event("", v.clone()).ok_or(no(400, "Bad event"))?;
    if e.end < e.start || e.all_day && e.end == e.start {
        return Err(no(400, "The specified time range is empty"));
    }
    if !e.all_day && !master_lines(v).is_empty() && !v["start"]["timeZone"].is_string() {
        return Err(no(400, "Missing time zone definition for start time"));
    }
    for l in master_lines(v).iter().filter(|l| l.starts_with("RRULE:")) {
        let until = l.split(';').find_map(|p| p.strip_prefix("UNTIL="));
        if until.is_some_and(|u| (u.len() == 8) != e.all_day) || l.contains("COUNT=") && until.is_some() || Rule::parse(l).is_none() {
            return Err(no(400, &format!("Invalid recurrence rule: {l}")));
        }
    }
    let list = v["reminders"]["overrides"].as_array().cloned().unwrap_or_default();
    if list.len() > 5 || list.iter().any(|r| !r["minutes"].as_i64().is_some_and(|m| (0..=40320).contains(&m))) {
        return Err(no(400, "Invalid reminders"));
    }
    Ok(())
}

impl Pretend {
    pub fn new(events: Vec<(&str, Value)>) -> Pretend {
        Pretend::with(events, |_, _| Trouble::No)
    }

    /// `trouble`: what goes wrong with the request with that number.
    pub fn with(events: Vec<(&str, Value)>, trouble: impl Fn(usize, &str) -> Trouble + Send + Sync + 'static) -> Pretend {
        let g = Pretend { events: Mutex::default(), log: Mutex::default(), now: Mutex::new(local_midnight(day(2026, 12, 24)).to_utc()), strict: AtomicBool::new(false), trouble: Box::new(trouble) };
        for (cal, v) in events {
            check(&v).unwrap_or_else(|e| panic!("{e}: {v}"));
            g.events.lock().unwrap().insert(key(at_home(cal), v["id"].as_str().unwrap()), v);
        }
        g
    }

    fn call<T>(&self, what: String, f: impl FnOnce(&mut Events) -> Result<T, String>) -> Result<T, String> {
        let nr = {
            let mut log = self.log.lock().unwrap();
            log.push(what.clone());
            log.len() - 1
        };
        let mut all = self.events.lock().unwrap();
        match (self.trouble)(nr, &what) {
            Trouble::No => f(&mut all),
            Trouble::Refused(s) => Err(no(s, "no")),
            Trouble::Offline => Err("Network error: dns".into()),
            Trouble::Lost => {
                let _ = f(&mut all);
                Err("Network error: timed out".into())
            }
        }
    }

    fn time(&self) -> Value {
        json!(self.now.lock().unwrap().to_rfc3339())
    }

    /// An event, or one of a series.
    pub fn find(all: &Events, cal: &str, id: &str) -> Option<Value> {
        let cal = at_home(cal);
        if let Some(v) = all.get(&key(cal, id)) {
            return Some(v.clone());
        }
        let (base, stamp) = id.rsplit_once('_')?;
        let master = all.get(&key(cal, base)).filter(|m| !gone(m))?;
        let d = NaiveDate::parse_from_str(stamp.get(..8)?, "%Y%m%d").ok()?;
        let e = occurrences(cal, master, d - Duration::days(2), d + Duration::days(2))?.into_iter().find(|e| e.id == id)?;
        let mut v = master.clone();
        v.as_object_mut()?.remove("recurrence");
        let time = |t| strip_nulls(time_json_tz(e.all_day, t, master["start"]["timeZone"].as_str()));
        (v["id"], v["recurringEventId"]) = (json!(id), json!(base));
        (v["originalStartTime"], v["start"], v["end"]) = (time(&e.start), time(&e.start), time(&e.end));
        Some(v)
    }

    /// What's on screen in Google Calendar on those days: every calendar's events, in order.
    pub fn shown(&self, from: NaiveDate, to: NaiveDate) -> Vec<Event> {
        let all = self.events.lock().unwrap();
        let mut out = vec![];
        // (those of a deleted series are gone, too)
        let there = |cal: &str, v: &Value| !gone(v) && v["recurringEventId"].as_str().is_none_or(|s| !gone(&all[&key(cal, s)]));
        for ((cal, _), v) in all.iter().filter(|((cal, _), v)| there(cal, v)) {
            if master_lines(v).is_empty() {
                out.extend(here(cal, v));
                continue;
            }
            let list = occurrences(cal, v, from - Duration::days(9), to + Duration::days(9)).unwrap_or_else(|| panic!("{v}"));
            let home = here(cal, v).unwrap().cal_id;
            out.extend(list.into_iter().filter(|e| !all.contains_key(&key(cal, &e.id))).map(|e| Event { cal_id: home.clone(), ..e }));
        }
        in_order(out, from, to)
    }
}

/// Those between two days, sorted.
fn in_order(mut v: Vec<Event>, from: NaiveDate, to: NaiveDate) -> Vec<Event> {
    v.retain(|e| e.start_date() >= from && e.start_date() <= to);
    v.sort_by(|a, b| (a.start, &a.cal_id, &a.title, a.end).cmp(&(b.start, &b.cal_id, &b.title, b.end)));
    v
}

impl Google for Pretend {
    fn get(&self, cal: &str, id: &str) -> Result<Value, String> {
        Pretend::find(&self.events.lock().unwrap(), cal, id).ok_or(no(404, "Not Found"))
    }

    fn insert(&self, at: &str, body: &Value) -> Result<Event, String> {
        let (cal, mut id) = (at_home(at), body["id"].as_str().unwrap_or_default().to_string());
        self.call(format!("insert {id}"), |all| {
            let mut v = strip_nulls(body.clone());
            if birthdays::is(&v) {
                only(&v, &["id", "eventType", "summary", "start", "end", "recurrence", "visibility", "transparency", "colorId", "reminders", "birthdayProperties"])?;
                birthday(cal, &v)?;
                let kind = &v["birthdayProperties"];
                if !(kind.is_null() || *kind == json!({ "type": "birthday" })) {
                    return Err(no(400, "Invalid birthday: another kind"));
                }
                if self.strict.load(Ordering::Relaxed) && !id.is_empty() {
                    return Err(no(400, "Invalid birthday: it has an id"));
                }
                id = if id.is_empty() { edits::new_id() } else { id };
                (v["id"], v["birthdayProperties"]) = (json!(id), json!({ "type": "birthday" }));
            }
            if id.len() < 5 || !id.chars().all(|c| c.is_ascii_digit() || ('a'..='v').contains(&c)) {
                return Err(no(400, "Invalid resource id value"));
            }
            if all.contains_key(&key(cal, &id)) {
                return Err(no(409, "The requested identifier already exists"));
            }
            check(&v)?;
            (v["status"], v["iCalUID"], v["organizer"]) = (json!("confirmed"), json!(format!("{id}@google.com")), json!({ "self": true }));
            v["updated"] = self.time();
            all.insert(key(cal, &id), v.clone());
            Ok(parse_event(at, v).unwrap())
        })
    }

    fn patch(&self, at: &str, id: &str, body: &Value) -> Result<Event, String> {
        let cal = at_home(at);
        self.call(format!("patch {id}"), |all| {
            let old = Pretend::find(all, cal, id).ok_or(no(404, "Not Found"))?;
            if gone(&old) && body["status"] != "confirmed" {
                return Err(no(410, "Resource has been deleted"));
            }
            if birthdays::is(&old) {
                let back = gone(&old) && !self.strict.load(Ordering::Relaxed);
                only(body, if back { &["status"] } else { &["summary", "colorId", "reminders", "start", "end"] })?;
                if id.contains('_') {
                    return Err(no(400, "Invalid birthday: only one of them"));
                }
                let from_elsewhere = old["birthdayProperties"]["contact"].is_string() || old["birthdayProperties"]["type"] == "self";
                if from_elsewhere && !(body["start"].is_null() && body["end"].is_null()) {
                    return Err(no(400, "Invalid birthday: its day comes from elsewhere"));
                }
            }
            let (mut v, mut body) = (old.clone(), body.clone());
            if body["attendeesOmitted"] == true {
                // (only about yourself)
                let o = body.as_object_mut().unwrap();
                o.remove("attendeesOmitted");
                let me = o.remove("attendees").unwrap();
                assert_eq!(me.as_array().unwrap().len(), 1);
                for g in v["attendees"].as_array_mut().unwrap().iter_mut().filter(|g| g["email"] == me[0]["email"]) {
                    merge(g, &me[0]);
                }
            }
            merge(&mut v, &body);
            if master_lines(&v).is_empty() {
                v.as_object_mut().unwrap().remove("recurrence");
            }
            if birthdays::is(&v) {
                birthday(cal, &v)?;
            }
            check(&v)?;
            v["updated"] = self.time();
            all.insert(key(cal, id), v.clone());
            // occurrences that were changed on their own stay as long as there's still one there
            if v["recurrence"] != old["recurrence"] || v["start"] != old["start"] {
                let own: Vec<String> = all.iter().filter(|(k, x)| k.0 == cal && x["recurringEventId"] == id).map(|(k, _)| k.1.clone()).collect();
                for x in own {
                    let was = all.remove(&key(cal, &x)).unwrap();
                    if Pretend::find(all, cal, &x).is_some() {
                        all.insert(key(cal, &x), was);
                    }
                }
            }
            Ok(parse_event(at, v).unwrap())
        })
    }

    fn delete(&self, cal: &str, id: &str) -> Result<(), String> {
        let cal = at_home(cal);
        self.call(format!("delete {id}"), |all| {
            // (`Api` takes "gone already" for done)
            if let Some(mut v) = Pretend::find(all, cal, id) {
                if birthdays::is(&v) && id.contains('_') {
                    return Err(no(400, "Invalid birthday: only one of them"));
                }
                v["status"] = json!("cancelled");
                all.insert(key(cal, id), v);
            }
            Ok(())
        })
    }

    fn move_to(&self, cal: &str, id: &str, to: &str) -> Result<Event, String> {
        self.call(format!("move {id}"), |all| {
            if id.contains('_') {
                return Err(no(400, "cannotMoveInstance"));
            }
            if [cal, to].contains(&BIRTHDAYS_CAL) || all.get(&key(cal, id)).is_some_and(birthdays::is) {
                return Err(no(400, "A birthday can't be moved"));
            }
            let v = all.remove(&key(cal, id)).filter(|v| !gone(v)).ok_or(no(404, "Not Found"))?;
            all.insert(key(to, id), v.clone());
            for k in all.keys().filter(|k| k.0 == cal && k.1.starts_with(&format!("{id}_"))).cloned().collect::<Vec<_>>() {
                let v = all.remove(&k).unwrap();
                all.insert(key(to, &k.1), v);
            }
            Ok(parse_event(to, v).unwrap())
        })
    }

    fn uids(&self, cal: &str) -> Result<HashMap<String, String>, String> {
        self.call("uids".into(), |all| {
            let own = all.iter().filter(|(k, v)| k.0 == cal && !gone(v) && v["recurringEventId"].is_null());
            Ok(own.map(|(k, v)| (v["iCalUID"].as_str().unwrap_or_default().to_string(), k.1.clone())).collect())
        })
    }

    fn import(&self, cal: &str, body: &Value) -> Result<String, String> {
        let uid = body["iCalUID"].as_str().unwrap_or_default().to_string();
        self.call(format!("import {uid}"), |all| {
            if uid.is_empty() {
                return Err(no(400, "Missing iCalUID"));
            }
            let there = all.iter().find(|(k, v)| k.0 == cal && v["iCalUID"] == uid.as_str() && v["recurringEventId"].is_null()).map(|x| x.0.1.clone());
            let id = there.unwrap_or_else(edits::new_id);
            let mut v = strip_nulls(body.clone());
            // (all of these become usual events)
            v.as_object_mut().unwrap().retain(|k, _| !["eventType", "birthdayProperties"].contains(&k.as_str()));
            (v["id"], v["status"], v["organizer"], v["updated"]) = (json!(id), json!("confirmed"), json!({ "self": true }), self.time());
            check(&v)?;
            all.insert(key(cal, &id), v);
            Ok(id)
        })
    }
}

/// What can be seen of events: "work: Gym 2026-12-24 07:00 – 2026-12-24 08:00".
pub fn seen(v: &[Event]) -> Vec<String> {
    let time = |e: &Event, t: &DateTime<Local>| t.format(if e.all_day { "%Y-%m-%d" } else { "%Y-%m-%d %H:%M" }).to_string();
    v.iter().map(|e| format!("{}: {} {} – {}", e.cal_id, e.title, time(e, &e.start), time(e, &e.end))).collect()
}

pub fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

/// An event on `d`, here. No length: all day.
pub fn single(id: &str, title: &str, d: NaiveDate, minute: i64, len: i64) -> Value {
    let (s, e) = if len == 0 { (local_midnight(d), local_midnight(d + Duration::days(1))) } else { (local_at(d, minute), local_at(d, minute + len)) };
    let t = |t| strip_nulls(time_json_tz(len == 0, t, Some(HOME)));
    json!({ "id": id, "status": "confirmed", "summary": title, "start": t(&s), "end": t(&e), "organizer": { "self": true }, "iCalUID": format!("{id}@google.com") })
}

pub fn repeating(id: &str, title: &str, d: NaiveDate, minute: i64, len: i64, lines: &[&str]) -> Value {
    let mut v = single(id, title, d, minute, len);
    v["recurrence"] = json!(lines);
    v
}

/// A birthday the way Google has it, on `d` every year since then. `contact`: "people/c1", if it's
/// one in Google Contacts.
pub fn a_birthday(id: &str, name: &str, d: NaiveDate, contact: Option<&str>) -> Value {
    let mut v = single(id, name, d, 0, 0);
    v["recurrence"] = json!([if (d.month(), d.day()) == (2, 29) { "RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=-1" } else { "RRULE:FREQ=YEARLY" }]);
    (v["eventType"], v["visibility"], v["transparency"]) = (json!("birthday"), json!("private"), json!("transparent"));
    v["reminders"] = json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": 9540 }] });
    v["birthdayProperties"] = strip_nulls(json!({ "type": "birthday", "contact": contact }));
    v
}

/// The same day some years earlier.
fn years_ago(d: NaiveDate) -> NaiveDate {
    (2..9).find_map(|i| d.with_year(d.year() - i)).unwrap()
}

/// Does it, again and again while the connection is bad.
pub fn done(g: &Pretend, job: &Job) -> Result<Option<Event>, String> {
    for _ in 0..200 {
        match job.run(g) {
            Err(e) if e.starts_with("Network error") => {}
            r => return r,
        }
    }
    panic!("it never gets there: {:?}", g.log.lock().unwrap());
}

/// Random numbers that can be repeated.
pub struct Dice(u64);

/// Which random sessions to try: `SEEDS=5` or `SEEDS=100-900`, or the first few (`quick` of them
/// in a debug build).
pub fn seeds(quick: u64, usual: u64) -> std::ops::RangeInclusive<u64> {
    let Ok(s) = std::env::var("SEEDS") else { return 1..=if cfg!(debug_assertions) { quick } else { usual } };
    let (a, b) = s.split_once('-').unwrap_or((&s, &s));
    a.parse().unwrap()..=b.parse().unwrap()
}

impl Dice {
    pub fn new(seed: u64) -> Dice {
        let mut d = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        (0..5).for_each(|_| _ = d.next());
        d
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 11
    }
    pub fn below(&mut self, n: i64) -> i64 {
        self.next() as i64 % n
    }
    /// So many times out of a hundred.
    pub fn often(&mut self, percent: i64) -> bool {
        self.below(100) < percent
    }
    pub fn one<T: Clone>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as i64) as usize].clone()
    }
}

// ---------------------------------------------------------------------------

#[test]
fn single_events() {
    let d = day(2026, 12, 24);
    let start = || vec![("a", single("gym00", "Gym", d, 420, 60)), ("a", single("trip0", "Trip", d, 0, 0))];
    let (from, to) = (day(2026, 12, 1), day(2027, 1, 31));
    let g = Pretend::new(start());
    let before = g.shown(from, to);
    let find = |t: &str| before.iter().find(|e| e.title == t).unwrap().clone();
    let (gym, trip) = (find("Gym"), find("Trip"));
    let changed = |e: &Event, f: &dyn Fn(&mut Event)| {
        let mut new = e.clone();
        f(&mut new);
        Work::Steps(Change::between(e, &new).steps(e, Some(HOME)))
    };
    let later = |e: &mut Event| (e.start, e.end) = (local_at(d, 600), local_at(d + Duration::days(1), 30));
    let works: Vec<(Work, Vec<&str>)> = vec![
        (Work::Steps(vec![adding("b", { let mut v = single("lunch", "Lunch", d, 720, 30); v["description"] = Value::Null; v })]), vec!["a: Trip 2026-12-24 – 2026-12-25", "a: Gym 2026-12-24 07:00 – 2026-12-24 08:00", "b: Lunch 2026-12-24 12:00 – 2026-12-24 12:30"]),
        (Work::Steps(vec![deleting(&gym)]), vec!["a: Trip 2026-12-24 – 2026-12-25"]),
        (changed(&gym, &later), vec!["a: Trip 2026-12-24 – 2026-12-25", "a: Gym 2026-12-24 10:00 – 2026-12-25 00:30"]),
        (changed(&gym, &|e| (e.title, e.cal_id) = ("Swim".into(), "b".into())), vec!["a: Trip 2026-12-24 – 2026-12-25", "b: Swim 2026-12-24 07:00 – 2026-12-24 08:00"]),
        // from the whole day to a time, and the other way
        (changed(&trip, &|e| (e.all_day, e.start, e.end) = (false, local_at(d, 600), local_at(d, 660))), vec!["a: Gym 2026-12-24 07:00 – 2026-12-24 08:00", "a: Trip 2026-12-24 10:00 – 2026-12-24 11:00"]),
        (changed(&gym, &|e| (e.all_day, e.start, e.end) = (true, local_midnight(d), local_midnight(d + Duration::days(2)))), vec!["a: Gym 2026-12-24 – 2026-12-26", "a: Trip 2026-12-24 – 2026-12-25"]),
        (
            Work::Steps(Change { rule: Some(vec!["RRULE:FREQ=WEEKLY;BYDAY=TH;COUNT=2".into()]), ..Default::default() }.steps(&gym, Some(HOME))),
            vec!["a: Trip 2026-12-24 – 2026-12-25", "a: Gym 2026-12-24 07:00 – 2026-12-24 08:00", "a: Gym 2026-12-31 07:00 – 2026-12-31 08:00"],
        ),
    ];
    for (work, want) in works {
        for bad in [false, true] {
            // each request gets there, but the first time its answer is lost
            let known = Mutex::new(HashSet::new());
            let g = Pretend::with(start(), move |_, what| if bad && known.lock().unwrap().insert(what.to_string()) { Trouble::Lost } else { Trouble::No });
            let job = Job::new(work.clone());
            let answer = done(&g, &job).unwrap_or_else(|e| panic!("{e}: {work:?}"));
            assert_eq!(seen(&g.shown(from, to)), want, "{work:?}");
            // the answer is what the event is now
            if let Some(e) = answer {
                assert!(want.contains(&seen(&[e])[0].as_str()));
            }
            done(&g, &Job::new(Work::Back(job.back()))).unwrap();
            assert_eq!(seen(&g.shown(from, to)), seen(&before), "undone: {work:?}");
        }
    }
}

#[test]
fn a_change_goes_on_where_it_was() {
    let d = day(2026, 12, 24);
    let start = vec![("a", repeating("sport", "Sport", d, 420, 60, &["RRULE:FREQ=DAILY;COUNT=10"]))];
    // the first step works, then the connection is gone for a while
    let g = Pretend::with(start, |nr, _| if (1..4).contains(&nr) { Trouble::Offline } else { Trouble::No });
    let ev = g.shown(d, d + Duration::days(20))[4].clone();
    let c = Change::field("summary", json!("Yoga"), json!("Sport"));
    let job = Job::new(Work::Series { ev: Box::new(ev), edit: Edit::Change(Box::new(c)), scope: Scope::Following, new_id: "other0".into(), tz: None });
    done(&g, &job).unwrap();
    assert_eq!(*g.log.lock().unwrap(), ["insert other0", "patch sport", "patch sport", "patch sport", "patch sport"]);
    let titles: Vec<String> = g.shown(d, d + Duration::days(20)).into_iter().map(|e| e.title).collect();
    assert_eq!(titles, [["Sport"; 4].to_vec(), ["Yoga"; 6].to_vec()].concat());
}

/// If one step is turned down, those before it are taken back.
#[test]
fn all_of_it_or_nothing() {
    let d = day(2026, 12, 24);
    let start = || vec![("a", repeating("sport", "Sport", d, 420, 60, &["RRULE:FREQ=DAILY;COUNT=10"])), ("a", single("gym00", "Gym", d, 420, 60))];
    let before = Pretend::new(start()).shown(d, d + Duration::days(20));
    let sport = before.iter().filter(|e| e.title == "Sport").nth(4).unwrap().clone();
    let gym = before.iter().find(|e| e.title == "Gym").unwrap().clone();
    let to_b = |e: &Event| Change::between(e, &Event { cal_id: "b".into(), title: "Other".into(), ..e.clone() });
    let whole = |scope| Work::Series { ev: Box::new(sport.clone()), edit: Edit::Change(Box::new(to_b(&sport))), scope, new_id: "other0".into(), tz: None };
    for work in [Work::Steps(to_b(&gym).steps(&gym, None)), Work::Steps(to_b(&sport).steps(&sport, None)), whole(Scope::Following), whole(Scope::All), whole(Scope::This)] {
        for bad in 0..2 {
            let g = Pretend::with(start(), move |nr, _| if nr == bad { Trouble::Refused(403) } else { Trouble::No });
            let e = done(&g, &Job::new(work.clone())).unwrap_err();
            assert_eq!(status_of(&e), 403);
            assert_eq!(seen(&g.shown(d, d + Duration::days(20))), seen(&before), "{bad}: {work:?}");
        }
    }
}

#[test]
fn guests_and_answers() {
    let d = day(2026, 12, 24);
    let person = |mail: &str, status: &str| json!({ "email": mail, "responseStatus": status });
    let mut team = repeating("team0", "Team", d, 600, 30, &["RRULE:FREQ=DAILY;COUNT=5"]);
    team["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "needsAction" }, person("dan@example.com", "accepted"), person("eve@example.com", "needsAction")]);
    let g = Pretend::new(vec![("a", team)]);
    let all = |g: &Pretend| g.shown(d, d + Duration::days(9));
    let who = |e: &Event| e.attendees.iter().map(|a| format!("{} {}", a.email.split('@').next().unwrap(), a.status)).collect::<Vec<_>>().join(", ");
    let third = all(&g)[2].clone();
    // "yes" to one of them, then "no" to all
    let answer = |new: &str, old: &str| Change { answer: Some([ME.into(), new.into(), old.into()]), ..Default::default() };
    let one = Job::new(Work::Steps(answer("accepted", "needsAction").steps(&third, None)));
    done(&g, &one).unwrap();
    assert_eq!(who(&all(&g)[2]), "me accepted, dan accepted, eve needsAction");
    assert_eq!(who(&all(&g)[1]), "me needsAction, dan accepted, eve needsAction");
    done(&g, &Job::new(Work::Back(one.back()))).unwrap();
    let whole = |c: Change, ev: &Event, scope| Job::new(Work::Series { ev: Box::new(ev.clone()), edit: Edit::Change(Box::new(c)), scope, new_id: "other0".into(), tz: None });
    let job = whole(answer("declined", "needsAction"), &all(&g)[1], Scope::All);
    done(&g, &job).unwrap();
    assert_eq!(who(&all(&g)[4]), "me declined, dan accepted, eve needsAction");
    done(&g, &Job::new(Work::Back(job.back()))).unwrap();
    // someone answers while a guest is added and another one leaves: that answer stays
    let ev = all(&g)[1].clone();
    let mut new = ev.clone();
    new.attendees.retain(|a| a.email != "dan@example.com");
    new.attendees.push(Attendee { email: "kim@example.com".into(), status: "needsAction".into(), ..Default::default() });
    let c = Change::between(&ev, &new);
    for (scope, len) in [(Scope::All, 5), (Scope::Following, 4), (Scope::This, 1)] {
        let mut events = g.events.lock().unwrap().clone();
        events.get_mut(&key("a", "team0")).unwrap()["attendees"][2]["responseStatus"] = json!("accepted");
        let g = Pretend::new(vec![("a", events[&key("a", "team0")].clone())]);
        let job = whole(c.clone(), &ev, scope);
        done(&g, &job).unwrap();
        let list = all(&g);
        assert_eq!(list.iter().filter(|e| who(e) == "me needsAction, eve accepted, kim needsAction").count(), len, "{scope:?}: {:?}", list.iter().map(who).collect::<Vec<_>>());
        assert_eq!(list.len(), 5);
        done(&g, &Job::new(Work::Back(job.back()))).unwrap();
        let mut left: Vec<String> = all(&g).iter().map(|e| { let mut v: Vec<&str> = e.attendees.iter().map(|a| a.email.split('@').next().unwrap()).collect(); v.sort(); v.join(" ") }).collect();
        left.dedup();
        assert_eq!(left, ["dan eve me"], "{scope:?}");
    }
}

/// "13 times" is about all of them, and changes to one occurrence stay when the series is cut.
#[test]
fn the_rest_of_a_series() {
    let d = day(2026, 12, 1);
    let g = Pretend::new(vec![("a", repeating("sport", "Sport", d, 420, 60, &["RRULE:FREQ=DAILY;COUNT=13", "EXDATE;TZID=Asia/Jerusalem:20261203T070000"]))]);
    let all = |g: &Pretend| g.shown(d, d + Duration::days(60));
    assert_eq!(all(&g).len(), 12);
    // the second one is at another time, the eighth is gone
    let (second, eighth, fifth) = (all(&g)[1].clone(), all(&g)[7].clone(), all(&g)[4].clone());
    let at_noon = Event { start: local_at(day(2026, 12, 2), 720), end: local_at(day(2026, 12, 2), 780), ..second.clone() };
    done(&g, &Job::new(Work::Steps(Change::between(&second, &at_noon).steps(&second, None)))).unwrap();
    done(&g, &Job::new(Work::Steps(vec![deleting(&eighth)]))).unwrap();
    let before = all(&g);
    assert_eq!(before.len(), 11);
    // from Dec 6 on it's an hour later
    let new = Event { start: fifth.start + Duration::hours(1), end: fifth.end + Duration::hours(1), ..fifth.clone() };
    let job = Job::new(Work::Series { ev: Box::new(fifth.clone()), edit: Edit::Change(Box::new(Change::between(&fifth, &new))), scope: Scope::Following, new_id: "other0".into(), tz: Some(HOME.into()) });
    done(&g, &job).unwrap();
    let rows = seen(&all(&g));
    assert_eq!(rows[..4], ["a: Sport 2026-12-01 07:00 – 2026-12-01 08:00", "a: Sport 2026-12-02 12:00 – 2026-12-02 13:00", "a: Sport 2026-12-04 07:00 – 2026-12-04 08:00", "a: Sport 2026-12-05 07:00 – 2026-12-05 08:00"]);
    assert_eq!(rows[4], "a: Sport 2026-12-06 08:00 – 2026-12-06 09:00");
    assert_eq!(rows.last().unwrap(), "a: Sport 2026-12-13 08:00 – 2026-12-13 09:00", "it still ends on the 13th day");
    // and the old one deletes nothing it shouldn't when it's taken back
    done(&g, &Job::new(Work::Back(job.back()))).unwrap();
    assert_eq!(all(&g).first().unwrap().title, "Sport");
    assert_eq!(seen(&all(&g))[1], "a: Sport 2026-12-02 12:00 – 2026-12-02 13:00");
}

/// An occurrence can't leave its series, so another event like it goes to the other calendar.
#[test]
fn one_of_a_series_to_another_calendar() {
    let d = day(2026, 12, 24);
    let g = Pretend::new(vec![("a", repeating("sport", "Sport", d, 420, 60, &["RRULE:FREQ=DAILY;COUNT=3"]))]);
    let all = |g: &Pretend| seen(&g.shown(d, d + Duration::days(9)));
    let before = all(&g);
    let ev = g.shown(d, d + Duration::days(9))[1].clone();
    let job = Job::new(Work::Steps(Change::between(&ev, &Event { cal_id: "b".into(), title: "Swim".into(), ..ev.clone() }).steps(&ev, None)));
    let e = done(&g, &job).unwrap().unwrap();
    assert_eq!((e.cal_id.as_str(), e.title.as_str(), e.recurring()), ("b", "Swim", false));
    assert_eq!(all(&g), ["a: Sport 2026-12-24 07:00 – 2026-12-24 08:00", "b: Swim 2026-12-25 07:00 – 2026-12-25 08:00", "a: Sport 2026-12-26 07:00 – 2026-12-26 08:00"]);
    done(&g, &Job::new(Work::Back(job.back()))).unwrap();
    assert_eq!(all(&g), before);
}

#[test]
fn series_this_cant_work_out() {
    let d = day(2026, 12, 24);
    // the last weekday of the month, and every 2 weeks on several days
    for (rule, known) in [("RRULE:FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1", false), ("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH", true)] {
        let master = repeating("odd00", "Odd", d, 420, 60, &[rule]);
        assert_eq!(occurrences("a", &master, d, d + Duration::days(9)).is_some(), known);
        assert_eq!(edits::rule_here(&master).is_some(), known);
        let mut ev = parse_event("a", master.clone()).unwrap();
        (ev.recurring_event_id, ev.orig_start) = (Some("odd00".into()), Some(ev.start));
        let go = |new: Event, scope| {
            let c = Change::between(&ev, &new);
            series(&master, &ev, &Edit::Change(Box::new(c)), scope, "other0", Some(HOME))
        };
        // another title or time is no problem, another week is
        assert!(go(Event { title: "Even".into(), ..ev.clone() }, Scope::All).is_ok());
        let steps = go(Event { start: ev.start + Duration::hours(1), end: ev.end + Duration::hours(1), ..ev.clone() }, Scope::All).unwrap();
        let Step::Patch { body, .. } = &steps[0].0 else { panic!() };
        assert_eq!(body["recurrence"], json!([rule]));
        let week = Duration::days(8);
        assert!(go(Event { start: ev.start + week, end: ev.end + week, ..ev.clone() }, Scope::All).unwrap_err().contains("can't be moved"));
    }
}

// ---------------------------------------------------------------------------
// Whatever is done to any series

/// Some series in some time zone, and whether the days it's on are simple to move.
fn random_series(r: &mut Dice) -> (Value, bool) {
    let zone = r.one(&[HOME, HOME, HOME, "America/New_York", "Asia/Tokyo", "Europe/London"]);
    let place = Place::of(Some(zone));
    let d = day(2026, 1, 1) + Duration::days(r.below(700));
    let all_day = r.often(25);
    let (start, end) = if all_day {
        (local_midnight(d), local_midnight(d + Duration::days(1 + r.below(3))))
    } else {
        let at = NaiveTime::from_num_seconds_from_midnight_opt(r.below(96) as u32 * 900, 0).unwrap();
        let s = place.moment(d.and_time(at)).with_timezone(&Local);
        (s, s + Duration::minutes(15 * (1 + r.below(40))))
    };
    // (the day it's on there, if that hour exists there)
    let d = if all_day { d } else { place.clock(start.to_utc()).date() };
    let code = |w: Weekday| ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][w.num_days_from_monday() as usize];
    let kind = r.below(9);
    let mut rule = match kind {
        0 => "FREQ=DAILY".to_string(),
        1 => format!("FREQ=DAILY;INTERVAL={}", 2 + r.below(3)),
        2 => format!("FREQ=WEEKLY;BYDAY={}", code(d.weekday())),
        3 => format!("FREQ=WEEKLY;INTERVAL=2;BYDAY={}", code(d.weekday())),
        4 => {
            let mut days: Vec<&str> = (0..7).filter(|_| r.often(35)).map(|i| code((d + Duration::days(i)).weekday())).collect();
            days.retain(|x| *x != code(d.weekday()));
            format!("FREQ=WEEKLY;BYDAY={}", [vec![code(d.weekday())], days].concat().join(","))
        }
        5 => format!("FREQ=MONTHLY;BYMONTHDAY={}", d.day()),
        6 => format!("FREQ=MONTHLY;BYDAY={}{}", if nth_in_month(d) == 5 { -1 } else { nth_in_month(d) }, code(d.weekday())),
        7 => "FREQ=YEARLY".to_string(),
        _ => format!("FREQ=WEEKLY;INTERVAL=2{};BYDAY={},{}", r.one(&["", ";WKST=SU"]), code(d.weekday()), code((d + Duration::days(1 + r.below(6))).weekday())),
    };
    match r.below(3) {
        0 => {}
        1 => rule += &format!(";COUNT={}", 3 + r.below(15)),
        _ => rule += &format!(";UNTIL={}", place.end_of(d + Duration::days(20 + r.below(400)), all_day)),
    }
    let time = |t: &DateTime<Local>| strip_nulls(time_json_tz(all_day, t, Some(zone)));
    let mut v = json!({ "id": "series", "status": "confirmed", "summary": "Class", "start": time(&start), "end": time(&end), "recurrence": [format!("RRULE:{rule}")], "organizer": { "self": true } });
    // (not every month has a 31st: "10 times" are over sooner on the 1st)
    let mut simple = !matches!(kind, 0 | 4 | 8) && !(kind == 5 && d.day() > 28);
    if r.often(25) {
        // one of them is left out
        let list = occurrences("a", &v, d, d + Duration::days(400)).unwrap();
        if let Some(e) = list.get(1 + r.below(4) as usize) {
            let line = if all_day { format!("EXDATE;VALUE=DATE:{}", e.start.format("%Y%m%d")) } else { format!("EXDATE:{}", e.start.to_utc().format("%Y%m%dT%H%M%SZ")) };
            v["recurrence"].as_array_mut().unwrap().push(json!(line));
            simple = false;
        }
    }
    (v, simple)
}

/// Something done to one of them.
fn random_change(r: &mut Dice, ev: &Event) -> Edit {
    if r.often(15) {
        return Edit::Delete;
    }
    let mut new = ev.clone();
    let by = |r: &mut Dice, days: i64, minutes: i64| (Duration::days(r.below(2 * days + 1) - days), 15 * (r.below(2 * minutes / 15 + 1) - minutes / 15));
    match r.below(6) {
        0 => new.title = "Lesson".into(),
        1 | 2 if !ev.all_day => {
            let (days, minutes) = if r.often(50) { by(r, 0, 300) } else { by(r, 3, 300) };
            let s = ev.start.date_naive() + days;
            let len = ev.end - ev.start;
            new.start = local_at(s, minute_of_day(&ev.start) as i64 + minutes);
            new.end = new.start + len;
        }
        3 if !ev.all_day => new.end = ev.start + Duration::minutes(15 * (1 + r.below(60))),
        4 => {
            // from a time to the whole day, or the other way
            let d = ev.start.date_naive() + Duration::days(r.below(3) - 1);
            new.all_day = !ev.all_day;
            let m = r.below(80) * 15;
            (new.start, new.end) = if new.all_day { (local_midnight(d), local_midnight(d + Duration::days(1 + r.below(2)))) } else { (local_at(d, m), local_at(d, m + 60)) };
        }
        _ => {
            let days = r.below(41) - 20;
            let go = |t: &DateTime<Local>| days_later(t, days);
            (new.start, new.end) = (go(&ev.start), go(&ev.end));
        }
    }
    if r.often(20) {
        new.cal_id = "b".into();
    }
    if r.often(30) {
        new.title = "Course".into();
    }
    let mut c = Change::between(ev, &new);
    if r.often(20) {
        c.rule = Some(if r.often(25) { vec![] } else { vec![r.one(&presets(new.start.date_naive())).to_rrule(new.all_day)] });
    }
    Edit::Change(Box::new(c))
}

#[test]
fn whatever_is_done_to_a_series() {
    let (mut refused, mut times) = (0, 0);
    for seed in seeds(400, 3000) {
        times += 1;
        let r = &mut Dice::new(seed);
        let (master, simple) = random_series(r);
        let first = parse_event("a", master.clone()).unwrap().start_date();
        let (from, to) = (first - Duration::days(60), first + Duration::days(900));
        let calm = Pretend::new(vec![("a", master.clone())]);
        let before = calm.shown(from, to);
        assert_eq!(before[0].start, parse_event("a", master.clone()).unwrap().start, "it starts with its first one: {master}");
        let ev = before[r.below(before.len().min(12) as i64) as usize].clone();
        let edit = random_change(r, &ev);
        let scope = r.one(&[Scope::This, Scope::Following, Scope::Following, Scope::All, Scope::All]);
        if let Edit::Change(c) = &edit {
            if c.is_empty() || scope == Scope::This && c.rule.is_some() {
                continue;
            }
        }
        let about = format!("seed {seed}: {scope:?} of {} in {} {}\n{edit:?}", seen(std::slice::from_ref(&ev))[0], master["start"]["timeZone"], master["recurrence"]);
        let work = Work::Series { ev: Box::new(ev.clone()), edit: edit.clone(), scope, new_id: "other0123".into(), tz: Some(HOME.into()) };
        let steps: Vec<Both> = match series(&master, &ev, &edit, scope, "other0123", Some(HOME)) {
            Ok(s) => s,
            Err(e) => {
                assert!(e.contains("can't be moved") && !simple, "{e}: {about}");
                refused += 1;
                continue;
            }
        };

        // ---- with a good connection and a bad one it comes out the same
        let job = Job::new(work.clone());
        done(&calm, &job).unwrap_or_else(|e| panic!("{e}: {about}"));
        let now = calm.shown(from, to);
        let luck = Mutex::new(Dice(seed + 77));
        let bad = Pretend::with(vec![("a", master.clone())], move |_, _| {
            let r = &mut *luck.lock().unwrap();
            if r.often(40) { r.one(&[Trouble::Lost, Trouble::Offline]) } else { Trouble::No }
        });
        done(&bad, &Job::new(work)).unwrap_or_else(|e| panic!("{e}: {about}"));
        assert_eq!(seen(&bad.shown(from, to)), seen(&now), "with a bad connection, {about}");

        // ---- the screen shows the same meanwhile
        let shown = after(&key("a", "series"), &master, &steps).iter().flat_map(|(k, v)| preview(k, v, from - Duration::days(9), to + Duration::days(9)).unwrap()).collect();
        if scope != Scope::This {
            assert_eq!(seen(&in_order(shown, from, to)), seen(&now), "on screen, {about}");
        }

        // ---- and it's what was asked for
        let orig = ev.orig_start.unwrap();
        let earlier = |v: &[Event]| seen(&v.iter().filter(|e| e.start < orig && e.title == "Class").cloned().collect::<Vec<_>>());
        match (&edit, scope) {
            (Edit::Delete, Scope::This) => assert_eq!(now.len(), before.len() - 1, "{about}"),
            (Edit::Delete, Scope::Following) => assert_eq!(seen(&now), earlier(&before), "{about}"),
            (Edit::Delete, Scope::All) => assert!(now.is_empty(), "{about}"),
            (Edit::Change(c), _) => {
                let t = c.times.unwrap_or(Times::of(&ev));
                let there = now.iter().any(|e| Times::of(e) == t && e.cal_id == c.to.clone().unwrap_or("a".into()));
                // ("every weekday" chosen on a Sunday isn't about that day)
                let on_it = |l: &Vec<String>| l.is_empty() || Rule::parse(&l[0]).unwrap().first_from(t.start.date_naive()) == t.start.date_naive();
                // (and "until 3:00" in the night the clocks change is another time in the others, or
                // 1:30 there twice)
                let usual_night = [Place::Here, Place::of(master["start"]["timeZone"].as_str())].iter().all(|p| {
                    let (s, e) = (p.clock(t.start.to_utc()), p.clock(t.end.to_utc()));
                    e - s == t.end - t.start && p.moment(s) == t.start
                });
                if c.rule.as_ref().map_or(simple || scope == Scope::This, |l| on_it(l) && !about.contains("EXDATE")) && (usual_night || scope == Scope::This) {
                    assert!(there, "it isn't where it was put, {about}\n{:#?}", &seen(&now)[..now.len().min(20)]);
                }
                let inside = t.start.date_naive() < to - Duration::days(70);
                match scope {
                    Scope::This => {
                        let rest = |v: &[Event]| seen(&v.iter().filter(|e| e.start != ev.start && Times::of(e) != t).cloned().collect::<Vec<_>>());
                        assert_eq!(rest(&now), rest(&before), "the others stay, {about}");
                    }
                    Scope::Following if c.rule.is_none() && inside => {
                        // (the new ones can also be earlier than that now)
                        let old: Vec<Event> = before.iter().filter(|e| e.start < orig).cloned().collect();
                        assert!(seen(&old).iter().all(|x| seen(&now).contains(x)), "the ones before it stay, {about}");
                    }
                    _ => {}
                }
                // as many as there were (every month has a 15th, but not a 31st)
                let ends = master["recurrence"][0].as_str().unwrap().contains("COUNT");
                let weekly = !about.contains("MONTHLY") && !about.contains("YEARLY");
                if simple && ends && weekly && c.rule.is_none() && inside {
                    assert_eq!(now.len(), before.len(), "{about}");
                }
                if c.rule.as_ref().is_some_and(|r| r.is_empty()) && scope == Scope::All {
                    assert_eq!(now.len(), 1, "only that one is left, {about}");
                }
            }
        }

        // ---- undone, it's as it was
        done(&calm, &Job::new(Work::Back(job.back()))).unwrap_or_else(|e| panic!("undo, {e}: {about}"));
        assert_eq!(seen(&calm.shown(from, to)), seen(&before), "undone, {about}");
    }
    assert!(refused < times / 20, "{refused} refused");
}

// ---------------------------------------------------------------------------
// The app, with its changes going to the pretend Google

pub struct Twin {
    pub r: Rig,
    pub g: Arc<Pretend>,
    from: NaiveDate,
    to: NaiveDate,
    /// That request (counted from now on, from 1) is turned down.
    refuse: Arc<AtomicUsize>,
    /// An occurrence was changed on its own. (Such changes are lost when its series is cut in two,
    /// and don't come back with Undo.)
    own: bool,
    /// The series in which that ever happened (as far as `same_but_those` saw it).
    those: HashSet<String>,
}

/// Everything about an event that matters.
pub fn whole(e: &Event) -> String {
    let mut guests: Vec<String> = e.attendees.iter().map(|a| format!("{} {}{}", a.email, a.status, if a.optional { " optional" } else { "" })).collect();
    guests.sort();
    let mut s = seen(std::slice::from_ref(e)).remove(0);
    let mut say = |name: &str, x: String| if !x.is_empty() { s += &format!(" | {name} {x}") };
    say("", if e.recurring() { "repeats".into() } else { String::new() });
    say("at", e.location.clone());
    say("text", e.description.clone());
    say("color", e.color_id.clone().unwrap_or_default());
    say("notify", if e.use_default_reminders { String::new() } else { format!("{:?}", e.reminders.iter().map(|r| r.minutes).collect::<Vec<_>>()) });
    say("", if e.notify_end { "and when it ends".into() } else { String::new() });
    say("", if e.transparent { "free".into() } else { String::new() });
    say("", if matches!(e.visibility.as_str(), "" | "default") { String::new() } else { e.visibility.clone() });
    say("with", guests.join(", "));
    say("", if e.guests_can_modify || !e.guests_can_invite || !e.guests_can_see { format!("guests {} {} {}", e.guests_can_modify, e.guests_can_invite, e.guests_can_see) } else { String::new() });
    s
}

impl Twin {
    pub fn new(w: f32, h: f32, events: Vec<(&str, Value)>) -> Twin {
        let refuse = Arc::new(AtomicUsize::new(0));
        let n = refuse.clone();
        let trouble = move |_: usize, _: &str| match n.load(Ordering::Relaxed) {
            0 => Trouble::No,
            left => {
                n.store(left - 1, Ordering::Relaxed);
                if left == 1 { Trouble::Refused(403) } else { Trouble::No }
            }
        };
        let g = Arc::new(Pretend::with(events, trouble));
        let mut r = Rig::new(w, h, true);
        r.app.toast = None;
        r.app.gtasks.clear();
        r.app.schedule.clear();
        r.app.task_meta.clear();
        r.app.rebuild_tasks();
        r.app.calendars.iter_mut().for_each(|c| c.time_zone = Some(HOME.into()));
        r.app.google = Some(g.clone());
        let m = month_start(ym_of(r.app.today));
        let mut t = Twin { r, g, from: add_months(m, -2), to: add_months(m, 5) - Duration::days(1), refuse, own: false, those: HashSet::new() };
        t.sync();
        t
    }

    /// Reads everything again, as the app does after a change.
    pub fn sync(&mut self) {
        let app = &mut self.r.app;
        app.buckets.retain(|k, _| k.0 == TASKS_CAL);
        let cals: Vec<String> = app.calendars.iter().map(|c| c.id.clone()).filter(|c| c != TASKS_CAL).collect();
        for ym in months_between(self.from, self.to) {
            cals.iter().for_each(|c| _ = app.buckets.insert((c.clone(), ym), vec![]));
        }
        self.g.shown(self.from, self.to).into_iter().for_each(|e| app.insert_local(e));
        let series = |v: &Value| !gone(v) && !master_lines(v).is_empty();
        app.masters = self.g.events.lock().unwrap().iter().filter(|(_, v)| series(v)).map(|(k, v)| (key(&here(&k.0, v).unwrap().cal_id, &k.1), v.clone())).collect();
    }

    fn on_screen(&self) -> Vec<Event> {
        let mut known = HashSet::new();
        let all = self.r.app.buckets.iter().filter(|(k, _)| k.0 != TASKS_CAL).flat_map(|(_, v)| v);
        in_order(all.filter(|e| known.insert(e.key())).cloned().collect(), self.from, self.to)
    }

    pub fn there(&self) -> Vec<String> {
        sorted(&self.g.shown(self.from, self.to))
    }

    /// The screen shows what's there. (Not in calendars that were deleted.)
    #[track_caller]
    pub fn same(&self, about: &str) {
        let matters = |e: &Event| self.r.app.calendars.iter().any(|c| c.id == e.cal_id) && e.recurring_event_id.as_ref().is_none_or(|s| !self.those.contains(s));
        let of = |mut v: Vec<Event>| {
            v.retain(matters);
            sorted(&v)
        };
        let (here, there) = (of(self.on_screen()), of(self.g.shown(self.from, self.to)));
        let only = |a: &[String], b: &[String]| a.iter().filter(|x| !b.contains(x)).take(8).cloned().collect::<Vec<_>>();
        assert!(here == there, "{about}\non screen: {:#?}\nat Google: {:#?}\n{} and {}", only(&here, &there), only(&there, &here), here.len(), there.len());
    }

    /// The same, but for series in which occurrences were ever changed on their own: those aren't
    /// known until everything is read again, and don't come back with Undo.
    #[track_caller]
    pub fn same_but_those(&mut self, about: &str) {
        self.those.extend(self.g.events.lock().unwrap().values().filter_map(|v| v["recurringEventId"].as_str().map(String::from)));
        // (and what was cut off from them)
        for w in &self.r.app.sent {
            if let Work::Series { ev, new_id, .. } = w && self.those.contains(ev.recurring_event_id.as_deref().unwrap_or_default()) {
                self.those.insert(new_id.clone());
            }
        }
        self.same(about);
    }

    pub fn said(&self) -> String {
        self.r.app.toast.as_ref().map(|t| t.msg.clone()).unwrap_or_default()
    }

    /// How many others of its series were changed on their own.
    fn changed(&self, ev: &Event) -> usize {
        let Some(sid) = &ev.recurring_event_id else { return 0 };
        self.g.events.lock().unwrap().values().filter(|v| v["recurringEventId"] == sid.as_str()).count()
    }

    /// Does something. Says what, and whether the screen shows all of it before it's read again.
    fn act(&mut self, d: &mut Dice, singles: bool) -> (String, bool) {
        let app = &mut self.r.app;
        let list: Vec<Event> = {
            let mut v: Vec<Event> = app.buckets.iter().filter(|(k, _)| k.0 != TASKS_CAL).flat_map(|(_, v)| v).filter(|e| e.start_date() >= app.today - Duration::days(20) && e.start_date() <= app.today + Duration::days(60)).cloned().collect();
            v.sort_by_key(|e| (e.start, e.key()));
            v
        };
        let ev = if list.is_empty() { None } else { Some(d.one(&list)) };
        let mut kind = d.below(14);
        // (there's no way to drag or to copy a birthday)
        if ev.as_ref().is_some_and(|e| !app.movable(e)) && matches!(kind, 6 | 7 | 11) {
            kind = 2;
        }
        let what;
        match (&ev, kind) {
            (_, 0) if d.often(40) => {
                app.new_birthday(app.today + Duration::days(d.below(40)));
                let mut ed = app.editor.take().unwrap();
                ed.title = d.one(&["Kim", "סבתא"]).into();
                ed.color_id = d.one(&[None, Some("5".to_string())]);
                what = format!("new birthday {} {}", ed.title, ed.sd);
                assert!(app.save_editor(&mut ed), "{what}: {:?}", ed.error);
            }
            (Some(ev), 2..=5) if ev.birthday() => {
                app.open_edit(ev);
                let mut ed = app.editor.take().unwrap();
                ed.opened_as = "(opened)".into();
                random_details(d, &mut ed);
                if d.often(50) && ev.contact.is_none() {
                    let near = ed.sd + Duration::days(d.below(15) - 7);
                    ed.set_day(d.one(&[near, day(2028, 2, 29)]));
                }
                what = format!("edit {} to {:?} {}", whole(ev), ed.title, ed.sd);
                assert!(app.save_editor(&mut ed), "{what}: {:?}", ed.error);
            }
            (None, _) | (_, 0 | 1) => {
                let day = app.today + Duration::days(d.below(40));
                let all_day = d.often(30);
                let (s, e) = if all_day { (local_midnight(day), local_midnight(day + Duration::days(1 + d.below(3)))) } else { (local_at(day, 30 * d.below(48)), right_now()) };
                let e = if all_day { e } else { s + Duration::minutes(15 * (1 + d.below(20))) };
                app.open_quick(s, e, all_day, Rect::NOTHING);
                let mut ed = app.quick.take().unwrap().ed;
                ed.title = d.one(&["Lunch", "קפה עם Dan", "Call", ""]).into();
                random_details(d, &mut ed);
                if d.often(40) {
                    ed.rule = Some(d.one(&presets(day)));
                }
                what = format!("new {} {:?} {} – {} {:?}", ed.title, ed.rule.as_ref().map(|r| r.to_rrule(all_day)), s, e, ed.cal_id);
                assert!(app.save_editor(&mut ed), "{what}: {:?}", ed.error);
            }
            (Some(ev), 2..=5) => {
                app.open_edit(ev);
                let mut ed = app.editor.take().unwrap();
                ed.opened_as = "(opened)".into();
                random_details(d, &mut ed);
                if d.often(40) {
                    ed.set_day(ed.sd + Duration::days(d.below(15) - 7));
                }
                if d.often(30) && !ed.all_day {
                    ed.set_start(15 * d.below(80) as u32);
                }
                if d.often(20) && !ed.all_day {
                    ed.set_end((ed.sm + 15 * (1 + d.below(30) as u32)) % 1440);
                }
                if d.often(10) {
                    ed.set_all_day(!ed.all_day, 60, None);
                }
                if d.often(15) {
                    ed.rule = if d.often(30) { None } else { Some(d.one(&presets(ed.sd))) };
                }
                what = format!("edit {} to {:?} {} {}–{} {} all day {} {:?} {}", whole(ev), ed.title, ed.sd, ed.sm, ed.ed, ed.em, ed.all_day, ed.rule.as_ref().map(|r| r.to_rrule(ed.all_day)), ed.cal_id);
                assert!(app.save_editor(&mut ed), "{what}: {:?}", ed.error);
            }
            (Some(ev), 6 | 7) => {
                let (days, minutes) = (d.below(15) - 7, 15 * (d.below(41) - 20));
                let switch = d.often(15);
                let (s, e, all_day) = match (ev.all_day, switch) {
                    (true, false) => (days_later(&ev.start, days), days_later(&ev.end, days), true),
                    (true, true) => (local_at(ev.start_date(), 600), local_at(ev.start_date(), 660), false),
                    (false, true) => (local_midnight(ev.start_date()), local_midnight(ev.start_date() + Duration::days(1)), true),
                    (false, false) => {
                        let s = local_at(ev.start_date() + Duration::days(days), (minute_of_day(&ev.start) as i64 + minutes).clamp(0, 1425));
                        (s, s + (ev.end - ev.start), false)
                    }
                };
                what = format!("drag {} to {s} – {e} all day {all_day}", whole(ev));
                app.request_reschedule(ev.key(), s, e, all_day);
            }
            (Some(ev), 8) => {
                what = format!("delete {}", whole(ev));
                app.request_delete(ev.key());
            }
            (Some(ev), 9) => {
                let color = d.one(&[None, Some("3".to_string()), Some("11".to_string())]);
                what = format!("color {} {color:?}", whole(ev));
                app.actions.push(Action::Recolor(ev.key(), color));
                self.r.frames(1);
            }
            (Some(ev), 10) => {
                what = format!("answer {}", whole(ev));
                app.rsvp(ev.key(), d.one(&["accepted", "declined", "tentative"]));
            }
            (Some(ev), 11) => {
                app.open_duplicate(ev);
                let mut ed = app.editor.take().unwrap();
                random_details(d, &mut ed);
                if d.often(50) {
                    ed.set_day(ed.sd + Duration::days(d.below(9) - 4));
                }
                what = format!("copy {} to {} {:?}", whole(ev), ed.sd, ed.rule.as_ref().map(|r| r.to_rrule(ed.all_day)));
                assert!(app.save_editor(&mut ed), "{what}: {:?}", ed.error);
            }
            _ => {
                self.r.app.undo_last();
                self.r.frames(3);
                return (format!("undo: {}", self.said()), !self.own);
            }
        }
        let mut clear = true;
        let mut about = what;
        if let Some(x) = self.r.app.scope.take() {
            let allow: Vec<Scope> = x.allow.iter().copied().filter(|s| singles || !x.ev.recurring() || *s != Scope::This).collect();
            if allow.is_empty() {
                return (format!("{about}: nothing"), true);
            }
            let scope = d.one(&allow);
            about = format!("{scope:?}: {about}");
            clear = scope == Scope::This || self.changed(&x.ev) == 0;
            self.own |= scope == Scope::This && x.ev.recurring();
            self.r.app.run_scoped(x, scope);
        }
        self.r.frames(3);
        (about, clear)
    }
}

/// In the order of what they say.
fn sorted(v: &[Event]) -> Vec<String> {
    let mut out: Vec<String> = v.iter().map(whole).collect();
    out.sort();
    out
}

/// Changes some things in the editor.
fn random_details(d: &mut Dice, ed: &mut crate::editor::Editor) {
    let guest = |mail: &str| Attendee { email: mail.into(), status: "needsAction".into(), ..Default::default() };
    if d.often(30) {
        ed.title = d.one(&["Swim", "Review", "שיעור"]).into();
    }
    if d.often(15) {
        ed.location = d.one(&["", "Room 4", "הרצל 12"]).into();
    }
    if d.often(15) {
        ed.description = d.one(&["", "Bring the slides", "1 < 2 & 3"]).into();
    }
    if d.often(15) {
        ed.cal_id = d.one(&[ME, "work", "family"]).into();
    }
    if d.often(10) {
        ed.color_id = d.one(&[None, Some("5".to_string())]);
    }
    if d.often(20) {
        ed.notify.end = !ed.notify.end;
    }
    if d.often(15) {
        ed.notify.more = d.one(&[vec![], vec![Reminder { method: "popup".into(), minutes: 45 }]]);
    }
    if d.often(10) {
        ed.notify.default = !ed.notify.default;
    }
    if d.often(10) {
        ed.transparent = !ed.transparent;
    }
    if d.often(8) {
        ed.visibility = d.one(&["default", "private", "public"]).into();
    }
    if d.often(15) {
        if ed.guests.iter().any(|g| g.email == "dan@example.com") {
            ed.guests.retain(|g| g.email != "dan@example.com");
        } else {
            ed.guests.push(guest("dan@example.com"));
        }
    }
    if d.often(5) {
        ed.guests_can_modify = !ed.guests_can_modify;
    }
}

/// Some events and series to begin with.
pub fn some_events(d: &mut Dice) -> Vec<(&'static str, Value)> {
    let today = right_now().date_naive();
    let mut team = repeating("team0", "Team", today - Duration::days(14), 600, 30, &["RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"]);
    // (it starts on one of its days)
    let first = Rule::parse("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR").unwrap().first_from(today - Duration::days(14));
    (team["start"], team["end"]) = (single("x", "", first, 600, 30)["start"].take(), single("x", "", first, 600, 30)["end"].take());
    team["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "needsAction" }, { "email": "eve@example.com", "responseStatus": "accepted" }]);
    let mut party = single("party", "Party", today + Duration::days(3), 1200, 180);
    party["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "accepted" }, { "email": "eve@example.com", "responseStatus": "tentative" }]);
    vec![
        ("work", team),
        ("work", party),
        (ME, single("gym00", "Gym", today + Duration::days(1), 420, 60)),
        (ME, single("rent0", "Rent", today + Duration::days(5), 0, 0)),
        ("family", repeating("dinner", "Dinner", today - Duration::days(7), 1140, 120, &[presets(today)[1].to_rrule(false).as_str(), "EXDATE;TZID=Asia/Jerusalem:20200101T190000"])),
        ("family", repeating("trash", "Trash", today + Duration::days(d.below(5)), 0, 0, &["RRULE:FREQ=DAILY;INTERVAL=3;COUNT=9"])),
        (ME, a_birthday("mom00", "Mom", years_ago(today + Duration::days(d.below(20))), None)),
        (ME, a_birthday("dana0", "Dana", years_ago(today + Duration::days(4)), Some("people/c1"))),
    ]
}

/// Whatever is done to events in the app, the screen shows right away what Google has then, also
/// when it's undone.
#[test]
fn the_screen_shows_what_google_gets() {
    for seed in seeds(3, 24) {
        let d = &mut Dice::new(seed + 9);
        let mut t = Twin::new(1250.0, 820.0, some_events(d));
        t.g.strict.store(d.often(50), Ordering::Relaxed);
        t.same("at first");
        let mut done: Vec<String> = vec![];
        // (when Undo was turned down, the ones before it show what was there before both)
        let mut odd = false;
        for _ in 0..40 {
            let refused = d.often(8);
            let before = t.there();
            t.refuse.store(if refused { 1 + d.below(2) as usize } else { 0 }, Ordering::Relaxed);
            t.r.app.toast = None;
            let (what, clear) = t.act(d, seed % 2 == 0);
            // (a birthday that's turned down is sent again, without its id)
            let refused = refused && t.refuse.swap(0, Ordering::Relaxed) == 0 && !["Birthday added", "Birthday saved"].contains(&t.said().as_str());
            done.push(format!("{what}{}", if refused { " (refused)" } else { "" }));
            let about = || format!("seed {seed}:\n{}\nit says {:?}", done[done.len().saturating_sub(6)..].join("\n"), t.said());
            if refused {
                // (a deleted event that can't be brought back is made again)
                assert!(t.said().contains("Couldn't save") || what.starts_with("undo"), "{}", about());
                if !what.starts_with("undo") {
                    assert_eq!(t.there(), before, "turned down, {}", about());
                }
                odd |= what.starts_with("undo");
            } else {
                if !(odd && what.starts_with("undo")) {
                    assert!(!t.said().contains("Couldn't") && !t.said().contains("error"), "{}", about());
                    if clear {
                        t.same(&about());
                    }
                }
            }
            (t.r.app.editor, t.r.app.quick) = (None, None);
            t.sync();
        }
    }
}
