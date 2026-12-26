//! Google Tasks, plus *scheduled* tasks.
//!
//! Google Tasks shows a task as soon as it exists, whatever its due date. A scheduled task is
//! kept here (in `%APPDATA%\gcal-rs\scheduled_tasks.json`) and the background helper creates it
//! in Google Tasks only when its date and time arrive. Repeating tasks work the same way: each
//! occurrence is created when it comes due. Until then the task is shown in this calendar.

use crate::api::{self, Api, NO_CONNECTION};
use crate::config::{self, Turn};
use crate::edits::Scope;
use crate::model::local_at;
use crate::recur::{self, End, Rule};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Pseudo calendar id used for tasks shown in the calendar views.
pub const TASKS_CAL: &str = "__tasks";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TaskList {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct GTask {
    pub id: String,
    pub list: String,
    pub title: String,
    pub notes: String,
    pub due: Option<NaiveDate>,
    pub done: bool,
    pub link: Option<String>,
}

// ---------------------------------------------------------------------------
// Tasks that wait for their time

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct SchedTask {
    pub id: String,
    pub list: String,
    pub title: String,
    pub notes: String,
    /// First (or only) date.
    pub date: NaiveDate,
    /// Minute of the day; None = all day (appears at midnight).
    pub minute: Option<u32>,
    pub rrule: Option<String>,
    /// Local time of the latest occurrence already created in Google Tasks.
    pub last_created: Option<NaiveDateTime>,
    pub skip: Vec<NaiveDate>,
    /// It may be in Google Tasks already: it was sent, but the answer never came.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tried: bool,
}

impl SchedTask {
    pub fn rule(&self) -> Option<Rule> {
        self.rrule.as_deref().and_then(Rule::parse)
    }

    pub fn at(&self, d: NaiveDate) -> DateTime<Local> {
        local_at(d, self.minute.unwrap_or(0) as i64)
    }

    fn created(&self, d: NaiveDate) -> bool {
        self.last_created.is_some_and(|t| self.at(d).naive_local() <= t)
    }

    /// Occurrences in [from, to] that are not in Google Tasks yet.
    pub fn pending_between(&self, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        let dates = match self.rule() {
            Some(r) => r.occurrences(self.date, from, to),
            None => {
                if self.date >= from && self.date <= to { vec![self.date] } else { vec![] }
            }
        };
        dates.into_iter().filter(|d| !self.skip.contains(d) && !self.created(*d)).collect()
    }

    /// The latest occurrence that is due (time reached) and not created yet.
    pub fn due_now(&self, now: DateTime<Local>) -> Option<NaiveDate> {
        let today = now.date_naive();
        self.pending_between(self.date, today).into_iter().filter(|d| self.at(*d) <= now).next_back()
    }

    /// The same task without its occurrences from `d` on. None if nothing is left to create.
    fn ending_before(mut self, d: NaiveDate) -> Option<SchedTask> {
        let mut r = self.rule()?;
        let last = d - Duration::days(1);
        if self.pending_between(self.date, last).is_empty() {
            return None;
        }
        r.end = End::Until(last);
        self.rrule = Some(r.to_rrule(true));
        Some(self)
    }

    /// Nothing left to create.
    pub fn finished(&self) -> bool {
        let Some(r) = self.rule() else { return self.last_created.is_some() };
        let last = match r.end {
            End::Never => return false,
            End::Until(u) => u,
            End::Count(_) => self.date + Duration::days(366 * 50),
        };
        self.pending_between(self.date, last).is_empty()
    }

    /// What becomes of a task when its occurrence on `on` changes to `new` (None: it's deleted):
    /// only that one, or also those after it, or all that aren't in Google Tasks yet. `new_id` is
    /// for one that goes on by itself.
    pub fn changed(&self, on: NaiveDate, new: Option<&SchedTask>, scope: Scope, new_id: &str) -> Vec<SchedTask> {
        // (`last_created` and `skip` are about the occurrences there were)
        let like = |id: &str, new: &SchedTask| SchedTask { id: id.into(), last_created: None, skip: vec![], tried: false, ..new.clone() };
        let Some(rule) = self.rule() else { return new.map(|n| like(&self.id, n)).into_iter().collect() };
        if scope == Scope::This {
            let mut rest = self.clone();
            rest.skip.push(on);
            let one = new.map(|n| SchedTask { rrule: None, ..like(new_id, n) });
            return Some(rest).filter(|r| !r.finished()).into_iter().chain(one).collect();
        }
        let all = scope == Scope::All;
        let mut out: Vec<SchedTask> = if all { vec![] } else { self.clone().ending_before(on).into_iter().collect() };
        let Some(n) = new else { return out };
        let mut n = like(if out.is_empty() { &self.id } else { new_id }, n);
        let Some(mut chosen) = n.rule() else {
            out.push(n);
            return out;
        };
        let minute = n.minute.unwrap_or(0);
        let time = NaiveTime::from_hms_opt(minute / 60, minute % 60, 0).unwrap_or_default();
        let usual = recur::moved(&rule, self.date, on, n.date).filter(|m| m.rule == chosen);
        // "13 times" is about all of them
        let left = |from: NaiveDate| match rule.end {
            End::Count(c) => End::Count(c.saturating_sub(rule.occurrences(self.date, self.date, from - Duration::days(1)).len() as u32).max(1)),
            ref e => e.clone(),
        };
        match usual {
            Some(m) if all => {
                n.date = m.start;
                n.skip = self.skip.iter().map(|d| m.date(*d)).collect();
                n.last_created = self.last_created.map(|t| m.date(t.date()).and_time(time));
            }
            Some(m) => {
                n.skip = self.skip.iter().filter(|d| **d > on).map(|d| m.date(*d)).collect();
                if let End::Count(_) = rule.end {
                    chosen.end = left(on);
                }
            }
            None => {
                // it repeats in another way from the next one on
                let from = if all { self.pending_between(self.date, on).first().copied().unwrap_or(on) } else { on };
                n.date = chosen.first_with(n.date, from + (n.date - on));
                n.skip = self.skip.iter().copied().filter(|d| *d >= n.date).collect();
                if matches!(rule.end, End::Count(_)) && chosen.end == rule.end {
                    chosen.end = left(from);
                }
            }
        }
        n.rrule = Some(chosen.to_rrule(true));
        out.push(n);
        out
    }
}

fn path() -> std::path::PathBuf {
    config::data_dir().join("scheduled_tasks.json")
}

pub fn load_schedule() -> Vec<SchedTask> {
    config::read_json(&path()).ok().flatten().unwrap_or_default()
}

/// Read-modify-write of the schedule file.
pub fn update_schedule(f: impl FnOnce(&mut Vec<SchedTask>)) -> Vec<SchedTask> {
    let _turn = Turn::wait("schedule");
    let read = config::read_json(&path());
    let known = read.is_ok();
    let mut v: Vec<SchedTask> = read.ok().flatten().unwrap_or_default();
    f(&mut v);
    v.retain(|t| !t.finished());
    if let (true, Ok(s)) = (known, serde_json::to_string_pretty(&v)) {
        config::write_atomic(&path(), s);
    }
    v
}

pub fn new_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------------------
// What Google doesn't tell about tasks

/// What this app knows about a Google task that Google doesn't share with other apps:
/// its time of day and how it repeats. Kept by list + title, so it covers every instance
/// of a repeating task.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct TaskMeta {
    pub minute: Option<u32>,
    /// Display-only repeat rule: Google Tasks creates the instances itself.
    pub rrule: Option<String>,
    pub start: Option<NaiveDate>,
    /// The time is only about this one, not about the others with that name.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}

impl TaskMeta {
    pub fn is_empty(&self) -> bool {
        self.minute.is_none() && self.rrule.is_none() && !self.own
    }

    pub fn rule(&self) -> Option<(Rule, NaiveDate)> {
        Some((Rule::parse(self.rrule.as_deref()?)?, self.start?))
    }
}

pub type Metas = HashMap<String, TaskMeta>;

pub fn series_key(list: &str, title: &str) -> String {
    format!("{list}\t{}", title.trim())
}

/// The key of just one task (that has another time than others with its name).
pub fn own_key(list: &str, id: &str) -> String {
    format!("{list}\t\u{1}{id}")
}

pub fn is_own(key: &str) -> bool {
    key.contains("\t\u{1}")
}

fn meta_path() -> std::path::PathBuf {
    config::data_dir().join("task_meta.json")
}

pub fn load_task_meta() -> Metas {
    config::read_json(&meta_path()).ok().flatten().unwrap_or_default()
}

/// Read-modify-write of that file (the background helper writes to it, too).
pub fn update_task_meta(f: impl FnOnce(&mut Metas)) -> Metas {
    let _turn = Turn::wait("task-meta");
    let read = config::read_json(&meta_path());
    let known = read.is_ok();
    let was: Metas = read.ok().flatten().unwrap_or_default();
    let mut m = was.clone();
    f(&mut m);
    if let (true, Ok(s)) = (known && m != was, serde_json::to_string_pretty(&m)) {
        config::write_atomic(&meta_path(), s);
    }
    m
}

/// What's known about a task.
pub fn meta_of(all: &Metas, t: &GTask) -> TaskMeta {
    let mut m = all.get(&series_key(&t.list, &t.title)).cloned().unwrap_or_default();
    if let Some(own) = all.get(&own_key(&t.list, &t.id)) {
        (m.minute, m.own) = (own.minute, true);
    }
    m
}

/// Remembers that about a task.
pub fn put_meta(all: &mut Metas, t: &GTask, m: &TaskMeta) {
    let (key, own) = (series_key(&t.list, &t.title), own_key(&t.list, &t.id));
    let mut s = all.remove(&key).unwrap_or_default();
    (s.rrule, s.start) = (m.rrule.clone(), m.start);
    if m.own {
        all.insert(own, TaskMeta { minute: m.minute, own: true, ..Default::default() });
    } else {
        all.remove(&own);
        s.minute = m.minute;
    }
    if !s.is_empty() {
        all.insert(key, s);
    }
}

/// A change to what's remembered about tasks: what it's about, and that before and after it.
pub type MetaChange = (String, Option<TaskMeta>, Option<TaskMeta>);

pub fn meta_changes(was: &Metas, now: &Metas) -> Vec<MetaChange> {
    let keys: HashSet<&String> = was.keys().chain(now.keys()).filter(|k| was.get(*k) != now.get(*k)).collect();
    keys.into_iter().map(|k| (k.clone(), was.get(k).cloned(), now.get(k).cloned())).collect()
}

/// Takes such changes back.
pub fn metas_back<'a>(all: &mut Metas, changes: impl IntoIterator<Item = &'a MetaChange>) {
    for (k, was, _) in changes {
        match was {
            Some(m) => all.insert(k.clone(), m.clone()),
            None => all.remove(k),
        };
    }
}

/// What to remember about a task that's at `minute` now. If others have its name, that time is
/// only about this one.
pub fn timed(all: &Metas, gtasks: &[GTask], t: &GTask, minute: Option<u32>) -> TaskMeta {
    let key = series_key(&t.list, &t.title);
    let series = all.get(&key).cloned().unwrap_or_default();
    let others = series.rrule.is_some() || gtasks.iter().any(|x| x.id != t.id && series_key(&x.list, &x.title) == key);
    TaskMeta { minute, own: others && series.minute != minute, ..series }
}

/// Forgets what's known about tasks that are gone. `known`: what there was when they were read.
pub fn forget(all: &mut Metas, known: &HashSet<String>, gtasks: &[GTask]) {
    let there: HashSet<String> = gtasks.iter().flat_map(|t| [series_key(&t.list, &t.title), own_key(&t.list, &t.id)]).collect();
    all.retain(|k, _| there.contains(k) || !known.contains(k));
}

/// Remembers the time of a task that was just created in Google Tasks.
pub fn set_task_time(t: &GTask, minute: Option<u32>) {
    update_task_meta(|all| {
        let m = meta_of(all, t);
        // (others with that name have another time: that one stays)
        let own = m.minute != minute && !m.is_empty();
        put_meta(all, t, &TaskMeta { minute, own, ..m });
    });
}

/// Timed occurrences of Google tasks in [from, to] that are still open: the real instances plus
/// upcoming repeats (from the remembered rule) that Google hasn't created yet.
/// Returns (list, title, date, minute).
pub fn timed_occurrences(all: &Metas, gtasks: &[GTask], from: NaiveDate, to: NaiveDate) -> Vec<(String, String, NaiveDate, u32)> {
    let mut out = vec![];
    for t in gtasks.iter().filter(|t| !t.done) {
        if let (Some(d), Some(minute)) = (t.due.filter(|d| *d >= from && *d <= to), meta_of(all, t).minute) {
            out.push((t.list.clone(), t.title.trim().to_string(), d, minute));
        }
    }
    for (key, m) in all {
        let (Some(minute), Some((rule, start)), Some((list, title))) = (m.minute, m.rule(), key.split_once('\t')) else { continue };
        let last = gtasks.iter().filter(|t| t.list == list && t.title.trim() == title).filter_map(|t| t.due).max();
        let lo = last.map_or(from, |l| (l + Duration::days(1)).max(from));
        out.extend(rule.occurrences(start, lo, to).into_iter().map(|d| (list.to_string(), title.to_string(), d, minute)));
    }
    out.sort();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Changes at Google

/// A task, wherever it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    /// In Google Tasks, with what's only known here.
    Google { task: GTask, meta: TaskMeta },
    /// Waiting here for its time.
    Here(SchedTask),
}

/// Takes `out` out of the schedule and puts `into` in.
pub fn swap_schedule(v: &mut Vec<SchedTask>, out: &[SchedTask], into: &[SchedTask]) {
    let mut new = into.to_vec();
    for n in &mut new {
        // the helper created one since: that one isn't created again
        let (now, o) = (v.iter().find(|t| t.id == n.id), out.iter().find(|t| t.id == n.id));
        let later = now.zip(o).and_then(|(now, o)| now.last_created.filter(|t| o.last_created.is_none_or(|x| *t > x)));
        if let Some(t) = later {
            let same = n.at(t.date()).naive_local();
            n.last_created = Some(n.last_created.map_or(same, |x| x.max(same)));
        }
    }
    v.retain(|t| !out.iter().chain(into).any(|x| x.id == t.id));
    v.extend(new);
}

/// Google gives a new task its id. Until then it has one from here, and this knows which became
/// which. It also knows what was made in place of a deleted one (when that was undone).
#[derive(Clone, Default)]
pub struct TaskIds(Arc<Mutex<Ids>>);

#[derive(Default)]
struct Ids {
    real: HashMap<String, String>,
    instead: HashMap<String, String>,
}

const NEW: &str = "new-";

impl TaskIds {
    pub fn fresh() -> String {
        format!("{NEW}{}", new_id())
    }

    fn get<R>(&self, f: impl FnOnce(&mut Ids) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The id a task has by now.
    pub fn now(&self, id: &str) -> String {
        self.get(|m| {
            let mut id = id;
            while let Some(next) = m.instead.get(id).or_else(|| m.real.get(id)) {
                id = next;
            }
            id.to_string()
        })
    }

    /// Google calls `new` that.
    pub fn set(&self, new: &str, real: &str) {
        self.get(|m| m.real.insert(new.into(), real.into()));
    }

    /// `new` was made in place of `old`.
    pub fn instead(&self, old: &str, new: &str) {
        self.get(|m| m.instead.insert(old.into(), new.into()));
    }

    /// Both are the same task by now.
    pub fn same(&self, a: &str, b: &str) -> bool {
        a == b || self.now(a) == self.now(b)
    }

    /// Google has never heard of it (nor of one it was made in place of).
    pub fn unsent(&self, id: &str) -> bool {
        self.get(|m| {
            let mut id = id;
            while id.starts_with(NEW) && !m.real.contains_key(id) {
                match m.instead.iter().find(|x| x.1 == id) {
                    Some((old, _)) => id = old,
                    None => return true,
                }
            }
            false
        })
    }

    /// What Google calls it. None if it isn't there.
    fn at_google(&self, id: &str) -> Option<String> {
        if id.starts_with(NEW) { self.get(|m| m.real.get(id).cloned()) } else { Some(id.to_string()) }
    }

    /// Times that are only about one task are kept by its id: the one it has at Google.
    pub fn settle(&self, all: &mut Metas) {
        let id = |k: &str| Some(k.split_once("\t\u{1}")?).filter(|(_, id)| id.starts_with(NEW)).map(|(l, id)| (l.to_string(), id.to_string()));
        let new: Vec<(String, String)> = all.keys().filter_map(|k| id(k).and_then(|(l, i)| Some((k.clone(), own_key(&l, &self.at_google(&i)?))))).collect();
        for (old, new) in new {
            all.remove(&old).map(|m| all.insert(new, m));
        }
    }
}

/// What this needs from Google Tasks (tests use a pretend one).
pub trait Google {
    fn list(&self, list: &str) -> Result<Vec<GTask>, String>;
    fn add(&self, t: &GTask) -> Result<GTask, String>;
    fn patch(&self, list: &str, id: &str, body: &Value) -> Result<(), String>;
    fn delete(&self, list: &str, id: &str) -> Result<(), String>;
}

impl Google for Api {
    fn list(&self, list: &str) -> Result<Vec<GTask>, String> {
        self.tasks(list)
    }
    fn add(&self, t: &GTask) -> Result<GTask, String> {
        self.insert_task(&t.list, &t.title, &t.notes, t.due)
    }
    fn patch(&self, list: &str, id: &str, body: &Value) -> Result<(), String> {
        self.patch_task(list, id, body).map(|_| ())
    }
    fn delete(&self, list: &str, id: &str) -> Result<(), String> {
        self.delete_task(list, id)
    }
}

/// One request.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Add(GTask),
    Patch { list: String, id: String, body: Value },
    Delete { list: String, id: String },
}

impl Ask {
    /// The task it's about.
    pub fn id(&self) -> &str {
        match self {
            Ask::Add(t) => &t.id,
            Ask::Patch { id, .. } | Ask::Delete { id, .. } => id,
        }
    }
}

/// The fields that are different.
pub fn differences(old: &GTask, new: &GTask) -> Value {
    let mut m = Map::new();
    if new.title != old.title {
        m.insert("title".into(), json!(new.title));
    }
    if new.notes != old.notes {
        m.insert("notes".into(), json!(new.notes));
    }
    if new.due != old.due {
        m.insert("due".into(), json!(new.due.map(api::due_json)));
    }
    if new.done != old.done {
        m.insert("status".into(), json!(if new.done { "completed" } else { "needsAction" }));
        if !new.done {
            m.insert("completed".into(), Value::Null);
        }
    }
    Value::Object(m)
}

/// Changes `t` the way `old` was changed to `new`. (Something else about it may be newer.)
pub fn change_like(t: &mut GTask, old: &GTask, new: &GTask) {
    if new.title != old.title {
        t.title = new.title.clone();
    }
    if new.notes != old.notes {
        t.notes = new.notes.clone();
    }
    if new.due != old.due {
        t.due = new.due;
    }
    if new.done != old.done {
        t.done = new.done;
    }
}

/// Adds a task. `known`: the tasks there were. If it was tried before and the answer got lost
/// (`again`), it may be there already.
pub fn add_once(g: &impl Google, t: &GTask, known: &HashSet<String>, again: bool) -> Result<GTask, String> {
    if again {
        let same = |x: &GTask| !known.contains(&x.id) && x.title.trim() == t.title.trim() && x.notes.trim() == t.notes.trim() && x.due == t.due;
        if let Some(x) = g.list(&t.list)?.into_iter().find(same) {
            return Ok(x);
        }
    }
    g.add(t)
}

/// Adds a task that waited here: its occurrence on `d`.
pub fn add_due(g: &impl Google, t: &SchedTask, d: NaiveDate) -> Result<GTask, String> {
    let of = |list: &str| GTask { list: list.into(), title: t.title.clone(), notes: t.notes.clone(), due: Some(d), ..Default::default() };
    let add = |list: &str| add_once(g, &of(list), &HashSet::new(), t.tried);
    const USUAL: &str = "@default";
    if t.list.is_empty() {
        return add(USUAL);
    }
    match add(&t.list) {
        Err(e) if matches!(api::status_of(&e), 400 | 404) => add(USUAL), // (its list was deleted)
        r => r,
    }
}

/// Requests on their way to Google Tasks. When the connection breaks off, they go on where they
/// were.
pub struct TaskJob {
    asks: Vec<Ask>,
    known: HashSet<String>,
    ids: TaskIds,
    /// How many are done, and whether the next one was tried already.
    at: Mutex<(usize, bool)>,
}

impl TaskJob {
    pub fn new(asks: Vec<Ask>, known: HashSet<String>, ids: TaskIds) -> TaskJob {
        TaskJob { asks, known, ids, at: Mutex::default() }
    }

    pub fn run(&self, g: &impl Google) -> Result<(), String> {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(ask) = self.asks.get(at.0) {
            let again = std::mem::replace(&mut at.1, true);
            let r = match ask {
                Ask::Add(t) => {
                    let known = self.known.iter().map(|k| self.ids.at_google(k).unwrap_or_default()).collect();
                    add_once(g, t, &known, again).map(|real| self.ids.set(&t.id, &real.id))
                }
                // (one that never got there: that was said already)
                Ask::Patch { list, id, body } => self.ids.at_google(id).map_or(Ok(()), |id| g.patch(list, &id, body)),
                Ask::Delete { list, id } => self.ids.at_google(id).map_or(Ok(()), |id| g.delete(list, &id)),
            };
            if let Err(e) = r {
                // (turned down: that one certainly didn't arrive, but one before that may have)
                at.1 = e.starts_with(NO_CONNECTION) || again && api::can_wait(&e);
                return Err(e);
            }
            *at = (at.0 + 1, false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    #[test]
    fn scheduling() {
        let mut t = SchedTask { date: d(12, 12), minute: Some(15 * 60 + 15), ..Default::default() };
        assert_eq!(t.due_now(local_at(d(12, 12), 15 * 60)), None);
        assert_eq!(t.due_now(local_at(d(12, 12), 15 * 60 + 15)), Some(d(12, 12)));
        t.last_created = Some(t.at(d(12, 12)).naive_local());
        assert!(t.finished());

        let mut r = SchedTask { date: d(12, 7), minute: Some(9 * 60), rrule: Some("RRULE:FREQ=DAILY".into()), ..Default::default() };
        // first run late: only the latest missed occurrence is due
        assert_eq!(r.due_now(local_at(d(12, 9), 10 * 60)), Some(d(12, 9)));
        r.last_created = Some(r.at(d(12, 9)).naive_local());
        assert_eq!(r.due_now(local_at(d(12, 9), 23 * 60)), None);
        assert_eq!(r.pending_between(d(12, 1), d(12, 11)), vec![d(12, 10), d(12, 11)]);
        assert!(!r.finished());

        // "this and future ones": the earlier ones stay, or nothing does
        let cut = r.clone().ending_before(d(12, 12)).unwrap();
        assert_eq!(cut.pending_between(d(12, 1), d(12, 30)), vec![d(12, 10), d(12, 11)]);
        assert_eq!(r.clone().ending_before(d(12, 10)), None);

        // the last ones are skipped: nothing left to wait for
        let mut n = SchedTask { rrule: Some("RRULE:FREQ=DAILY;COUNT=4".into()), ..r };
        assert_eq!(n.pending_between(d(12, 1), d(12, 30)), vec![d(12, 10)]);
        n.skip.push(d(12, 10));
        assert!(n.finished());
    }

    /// Mondays and Thursdays at 9:00; those up to Dec 21 were created already.
    fn chores() -> SchedTask {
        SchedTask {
            id: "s".into(),
            title: "Chores".into(),
            date: d(12, 7),
            minute: Some(9 * 60),
            rrule: Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TH;COUNT=12".into()),
            last_created: Some(d(12, 21).and_hms_opt(9, 0, 0).unwrap()),
            skip: vec![d(12, 31)],
            ..Default::default()
        }
    }
    fn days(v: &[SchedTask]) -> Vec<Vec<NaiveDate>> {
        v.iter().map(|t| t.pending_between(d(12, 1), NaiveDate::from_ymd_opt(2027, 2, 28).unwrap())).collect()
    }
    fn j(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, 1, day).unwrap()
    }

    #[test]
    fn one_of_several_changes() {
        let t = chores();
        // twelve of them: Dec 7 to Jan 14
        assert_eq!(days(&[t.clone()]), [vec![d(12, 24), d(12, 28), j(4), j(7), j(11), j(14)]]);
        // another title and time, on another day
        let new = SchedTask { title: "Shop".into(), date: d(12, 29), minute: Some(600), ..t.clone() };
        let v = t.changed(d(12, 28), Some(&new), Scope::This, "n");
        assert_eq!(days(&v), [vec![d(12, 24), j(4), j(7), j(11), j(14)], vec![d(12, 29)]]);
        assert_eq!((v[0].title.as_str(), v[1].title.as_str(), v[1].id.as_str(), v[1].minute, &v[1].rrule), ("Chores", "Shop", "n", Some(600), &None));
        // deleted
        assert_eq!(days(&t.changed(d(12, 28), None, Scope::This, "n")), [vec![d(12, 24), j(4), j(7), j(11), j(14)]]);
        assert_eq!(days(&t.changed(j(4), None, Scope::Following, "n")), [vec![d(12, 24), d(12, 28)]]);
        assert!(t.changed(d(12, 24), None, Scope::Following, "n").is_empty());
        assert!(t.changed(j(4), None, Scope::All, "n").is_empty());
        // the only one left
        let last = SchedTask { last_created: Some(j(11).and_hms_opt(9, 0, 0).unwrap()), ..t };
        assert!(last.changed(j(14), None, Scope::This, "n").is_empty());
    }

    #[test]
    fn all_of_them_change() {
        let t = chores();
        // the time: what's been created today isn't created again
        let new = SchedTask { minute: Some(15 * 60), date: d(12, 24), ..t.clone() };
        let v = t.changed(d(12, 24), Some(&new), Scope::All, "n");
        assert_eq!((v.len(), v[0].id.as_str(), v[0].last_created), (1, "s", Some(d(12, 21).and_hms_opt(15, 0, 0).unwrap())));
        assert_eq!(days(&v), days(&[t.clone()]));
        // Mondays go to Tuesday, Thursdays stay
        let moved = "RRULE:FREQ=WEEKLY;BYDAY=TU,TH;COUNT=12";
        let new = SchedTask { date: d(12, 29), rrule: Some(moved.into()), ..t.clone() };
        let v = t.changed(d(12, 28), Some(&new), Scope::All, "n");
        assert_eq!(days(&v), [vec![d(12, 24), d(12, 29), j(5), j(7), j(12), j(14)]]);
        // ...only from then on
        let v = t.changed(j(4), Some(&SchedTask { date: j(5), ..new }), Scope::Following, "n");
        assert_eq!(days(&v), [vec![d(12, 24), d(12, 28)], vec![j(5), j(7), j(12), j(14)]]);
        assert_eq!((v[0].id.as_str(), v[1].id.as_str()), ("s", "n"));
    }

    #[test]
    fn it_repeats_another_way() {
        let t = chores();
        let with = |rule: Option<&str>, on: NaiveDate| SchedTask { date: on, rrule: rule.map(Into::into), ..t.clone() };
        // on Fridays only, from the next one on; "12 times" was about all of them
        let fri = with(Some("RRULE:FREQ=WEEKLY;BYDAY=FR;COUNT=12"), d(12, 28));
        let v = t.changed(d(12, 28), Some(&fri), Scope::All, "n");
        assert_eq!((v[0].date, v[0].rrule.as_deref()), (d(12, 25), Some("RRULE:FREQ=WEEKLY;BYDAY=FR;COUNT=7")));
        assert_eq!(v[0].last_created, None);
        // three more, that's what was typed
        let v = t.changed(j(4), Some(&with(Some("RRULE:FREQ=DAILY;COUNT=3"), j(4))), Scope::Following, "n");
        assert_eq!(days(&v), [vec![d(12, 24), d(12, 28)], vec![j(4), j(5), j(6)]]);
        // not at all any more
        let v = t.changed(j(4), Some(&with(None, j(4))), Scope::Following, "n");
        assert_eq!(days(&v), [vec![d(12, 24), d(12, 28)], vec![j(4)]]);
        let v = t.changed(j(4), Some(&with(None, j(4))), Scope::All, "n");
        assert_eq!((days(&v), v[0].id.as_str()), (vec![vec![j(4)]], "s"));
        // one that didn't repeat
        let once = SchedTask { rrule: None, last_created: None, skip: vec![], ..t.clone() };
        let v = once.changed(once.date, Some(&with(Some("RRULE:FREQ=DAILY"), d(12, 26))), Scope::This, "n");
        assert_eq!((v.len(), v[0].id.as_str(), v[0].date), (1, "s", d(12, 26)));
    }

    fn g(id: &str, title: &str, due: NaiveDate, done: bool) -> GTask {
        GTask { id: id.into(), list: "L".into(), title: title.into(), due: Some(due), done, ..Default::default() }
    }

    #[test]
    fn times_google_doesnt_know() {
        // timed Google tasks: open instances plus upcoming repeats, not completed ones
        let mut meta = Metas::new();
        meta.insert(series_key("L", "Check"), TaskMeta { minute: Some(495), rrule: Some("RRULE:FREQ=WEEKLY;BYDAY=SU,TU,FR".into()), start: Some(d(12, 6)), ..Default::default() });
        meta.insert(series_key("L", "Bag"), TaskMeta { minute: Some(915), ..Default::default() });
        let mut gt = vec![g("1", "Check", d(12, 6), true), g("2", "Bag", d(12, 12), false), g("3", "Bag ", d(12, 5), true)];
        let got = |m: &Metas, gt: &[GTask]| timed_occurrences(m, gt, d(12, 6), d(12, 12)).into_iter().map(|o| (o.1, o.2, o.3)).collect::<Vec<_>>();
        let all = |v: &[(&str, NaiveDate, u32)]| v.iter().map(|x| (x.0.to_string(), x.1, x.2)).collect::<Vec<_>>();
        assert_eq!(got(&meta, &gt), all(&[("Bag", d(12, 12), 915), ("Check", d(12, 8), 495), ("Check", d(12, 11), 495)]));
        // one of them is at another time: the others aren't
        gt.push(g("4", "Check", d(12, 8), false));
        let m = meta_of(&meta, &gt[3]);
        assert!(m.minute == Some(495) && !m.own);
        put_meta(&mut meta, &gt[3], &TaskMeta { minute: Some(600), own: true, ..m.clone() });
        assert_eq!(got(&meta, &gt), all(&[("Bag", d(12, 12), 915), ("Check", d(12, 8), 600), ("Check", d(12, 11), 495)]));
        // or has none
        put_meta(&mut meta, &gt[3], &TaskMeta { minute: None, own: true, ..m.clone() });
        assert_eq!(got(&meta, &gt), all(&[("Bag", d(12, 12), 915), ("Check", d(12, 11), 495)]));
        // back again
        put_meta(&mut meta, &gt[3], &m);
        assert_eq!((meta.len(), meta_of(&meta, &gt[3])), (2, m));
        // a new one with a name others have
        let new = g("5", "Bag", d(12, 9), false);
        let _ = update_task_meta(|all| *all = meta.clone());
        set_task_time(&new, Some(500));
        let now = load_task_meta();
        assert_eq!((meta_of(&now, &new).minute, meta_of(&now, &gt[1]).minute), (Some(500), Some(915)));
        // files from before there was `own`
        let old: Metas = serde_json::from_str(r#"{"L\tBag":{"minute":915,"rrule":null,"start":null}}"#).unwrap();
        assert_eq!(old[&series_key("L", "Bag")], TaskMeta { minute: Some(915), ..Default::default() });
    }

    /// Google Tasks with a bad connection.
    #[derive(Default)]
    struct Pretend {
        tasks: RefCell<Vec<GTask>>,
        /// This many requests go wrong: they don't arrive, or the answer gets lost.
        lost: Cell<usize>,
        arrives: Cell<bool>,
        /// Turns down what's about this one.
        bad: RefCell<String>,
        log: RefCell<Vec<String>>,
    }
    impl Pretend {
        fn ask<R>(&self, what: String, f: impl FnOnce(&mut Vec<GTask>) -> R) -> Result<R, String> {
            if !self.bad.borrow().is_empty() && what.contains(&*self.bad.borrow()) {
                return Err("Google Tasks error 400: bad".into());
            }
            let n = self.lost.get();
            self.lost.set(n.saturating_sub(1));
            if n > 0 && !self.arrives.get() {
                return Err(format!("{NO_CONNECTION}: gone"));
            }
            self.log.borrow_mut().push(what);
            let r = f(&mut self.tasks.borrow_mut());
            if n > 0 { Err(format!("{NO_CONNECTION}: gone")) } else { Ok(r) }
        }
    }
    impl Google for Pretend {
        fn list(&self, list: &str) -> Result<Vec<GTask>, String> {
            self.ask("list".into(), |v| v.iter().filter(|t| t.list == list).cloned().collect())
        }
        fn add(&self, t: &GTask) -> Result<GTask, String> {
            self.ask(format!("add {}", t.title), |v| {
                v.push(GTask { id: format!("g{}", v.len()), done: false, ..t.clone() });
                v[v.len() - 1].clone()
            })
        }
        fn patch(&self, _: &str, id: &str, body: &Value) -> Result<(), String> {
            self.ask(format!("patch {id}"), |v| {
                let t = v.iter_mut().find(|t| t.id == id).unwrap();
                t.done = body["status"] == "completed";
            })
        }
        fn delete(&self, _: &str, id: &str) -> Result<(), String> {
            self.ask(format!("delete {id}"), |v| v.retain(|t| t.id != id))
        }
    }

    #[test]
    fn added_once_with_a_bad_connection() {
        let title = |p: &Pretend| p.tasks.borrow().iter().map(|t| (t.title.clone(), t.done)).collect::<Vec<_>>();
        for (lost, arrives) in [(0, true), (1, true), (1, false), (2, true), (3, true), (2, false)] {
            let p = Pretend { lost: Cell::new(lost), arrives: Cell::new(arrives), ..Default::default() };
            // (one just like it was there before)
            p.tasks.borrow_mut().extend([g("old", "Milk", d(12, 12), false), g("x", "Away", d(12, 1), false)]);
            let new = g("new-1", "Milk", d(12, 12), true);
            let ids = TaskIds::default();
            let asks = vec![
                Ask::Add(new),
                Ask::Patch { list: "L".into(), id: "new-1".into(), body: json!({ "status": "completed" }) },
                Ask::Delete { list: "L".into(), id: "x".into() },
            ];
            let job = TaskJob::new(asks, HashSet::from(["old".to_string(), "x".to_string()]), ids.clone());
            let mut tries = 1;
            while let Err(e) = job.run(&p) {
                assert!(e.starts_with(NO_CONNECTION));
                tries += 1;
                assert!(tries < 10);
            }
            assert_eq!(title(&p), [("Milk".to_string(), false), ("Milk".to_string(), true)], "{lost} {arrives}: {:?}", p.log.borrow());
            assert!(ids.now("new-1").starts_with('g'));
            assert_eq!(ids.now("other"), "other");
        }
    }

    #[test]
    fn nothing_is_deleted_if_the_new_one_didnt_work() {
        let p = Pretend { bad: RefCell::new("add".into()), ..Default::default() };
        p.tasks.borrow_mut().push(g("x", "Milk", d(12, 12), false));
        let ids = TaskIds::default();
        let job = TaskJob::new(vec![Ask::Add(g("new-1", "Milk", d(12, 12), false)), Ask::Delete { list: "L".into(), id: "x".into() }], HashSet::new(), ids.clone());
        assert!(job.run(&p).unwrap_err().contains("400"));
        assert_eq!(p.tasks.borrow().len(), 1);
        // and what's to be changed about that one later is no problem
        let job = TaskJob::new(vec![Ask::Patch { list: "L".into(), id: "new-1".into(), body: json!({}) }, Ask::Delete { list: "L".into(), id: "new-1".into() }], HashSet::new(), ids);
        assert_eq!(job.run(&p), Ok(()));
        assert!(p.log.borrow().is_empty());
    }

    #[test]
    fn only_what_changed_is_sent() {
        let a = g("1", "Milk", d(12, 12), false);
        assert_eq!(differences(&a, &a), json!({}));
        let b = GTask { title: "Oat milk".into(), due: Some(d(12, 13)), ..a.clone() };
        assert_eq!(differences(&a, &b), json!({ "title": "Oat milk", "due": "2026-12-13T00:00:00.000Z" }));
        assert_eq!(differences(&a, &GTask { due: None, done: true, ..a.clone() }), json!({ "due": null, "status": "completed" }));
        assert_eq!(differences(&GTask { done: true, ..a.clone() }, &a), json!({ "status": "needsAction", "completed": null }));
    }

    #[test]
    fn a_file_nobody_can_read_is_kept() {
        std::fs::write(path(), "[{\"id\":\"a\",").unwrap();
        assert!(load_schedule().is_empty());
        let v = update_schedule(|v| v.push(SchedTask { id: "b".into(), date: d(12, 12), ..Default::default() }));
        assert_eq!((v.len(), load_schedule()), (1, v));
        assert_eq!(std::fs::read_to_string(config::data_dir().join("scheduled_tasks.bad.json")).unwrap(), "[{\"id\":\"a\",");
    }
}
