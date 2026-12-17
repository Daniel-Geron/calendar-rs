//! Google Tasks, plus *scheduled* tasks.
//!
//! Google Tasks shows a task as soon as it exists, whatever its due date. A scheduled task is
//! kept here (in `%APPDATA%\gcal-rs\scheduled_tasks.json`) and the background helper creates it
//! in Google Tasks only when its date and time arrive. Repeating tasks work the same way: each
//! occurrence is created when it comes due. Until then the task is shown in this calendar.

use crate::config;
use crate::model::local_at;
use crate::recur::Rule;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

/// Pseudo calendar id used for tasks shown in the calendar views.
pub const TASKS_CAL: &str = "__tasks";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TaskList {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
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
    pub fn ending_before(mut self, d: NaiveDate) -> Option<SchedTask> {
        let mut r = self.rule()?;
        let last = d - chrono::Duration::days(1);
        if self.pending_between(self.date, last).is_empty() {
            return None;
        }
        r.end = crate::recur::End::Until(last);
        self.rrule = Some(r.to_rrule(true));
        Some(self)
    }

    /// Nothing left to create.
    pub fn finished(&self) -> bool {
        match (self.rule(), self.last_created) {
            (None, Some(_)) => true,
            (Some(r), Some(t)) => r.ends_by(self.date, t.date()),
            _ => false,
        }
    }
}

fn path() -> std::path::PathBuf {
    config::data_dir().join("scheduled_tasks.json")
}

pub fn load_schedule() -> Vec<SchedTask> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save_schedule(v: &[SchedTask]) {
    if let Ok(s) = serde_json::to_string_pretty(v) {
        config::write_atomic(&path(), s);
    }
}

/// Read-modify-write of the schedule file.
pub fn update_schedule(f: impl FnOnce(&mut Vec<SchedTask>)) -> Vec<SchedTask> {
    let mut v = load_schedule();
    f(&mut v);
    v.retain(|t| !t.finished());
    save_schedule(&v);
    v
}

fn meta_path() -> std::path::PathBuf {
    config::data_dir().join("task_meta.json")
}

/// What this app knows about a Google task that Google doesn't share with other apps:
/// its time of day and how it repeats. Keyed by list + title, so it covers every instance
/// of a repeating task.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct TaskMeta {
    pub minute: Option<u32>,
    /// Display-only repeat rule: Google Tasks creates the instances itself.
    pub rrule: Option<String>,
    pub start: Option<NaiveDate>,
}

impl TaskMeta {
    pub fn is_empty(&self) -> bool {
        self.minute.is_none() && self.rrule.is_none()
    }
}

pub fn series_key(list: &str, title: &str) -> String {
    format!("{list}\t{}", title.trim())
}

pub fn load_task_meta() -> std::collections::HashMap<String, TaskMeta> {
    std::fs::read_to_string(meta_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_task_meta(m: &std::collections::HashMap<String, TaskMeta>) {
    if let Ok(s) = serde_json::to_string_pretty(m) {
        config::write_atomic(&meta_path(), s);
    }
}

pub fn set_task_meta(key: &str, meta: TaskMeta) {
    let mut m = load_task_meta();
    if meta.is_empty() {
        m.remove(key);
    } else {
        m.insert(key.to_string(), meta);
    }
    save_task_meta(&m);
}

/// Remembers the time of a task this app just created in Google Tasks.
pub fn set_task_time(list: &str, title: &str, minute: Option<u32>) {
    let key = series_key(list, title);
    let mut m = load_task_meta().remove(&key).unwrap_or_default();
    m.minute = minute;
    set_task_meta(&key, m);
}

/// Timed occurrences of Google tasks in [from, to] that are still open: the real instances plus
/// upcoming repeats (from the remembered rule) that Google hasn't created yet.
/// Returns (list, title, date, minute).
pub fn timed_occurrences(
    meta: &std::collections::HashMap<String, TaskMeta>,
    gtasks: &[GTask],
    from: NaiveDate,
    to: NaiveDate,
) -> Vec<(String, String, NaiveDate, u32)> {
    let mut out = vec![];
    for (key, m) in meta {
        let (Some(minute), Some((list, title))) = (m.minute, key.split_once('\t')) else { continue };
        let inst: Vec<&GTask> = gtasks.iter().filter(|t| t.list == list && t.title.trim() == title).collect();
        let mut dates: Vec<NaiveDate> = inst.iter().filter(|t| !t.done).filter_map(|t| t.due).filter(|d| *d >= from && *d <= to).collect();
        if let (Some(rule), Some(start)) = (m.rrule.as_deref().and_then(Rule::parse), m.start) {
            let last = inst.iter().filter_map(|t| t.due).max();
            let lo = last.map_or(from, |l| (l + chrono::Duration::days(1)).max(from));
            dates.extend(rule.occurrences(start, lo, to));
        }
        dates.sort();
        dates.dedup();
        out.extend(dates.into_iter().map(|d| (list.to_string(), title.to_string(), d, minute)));
    }
    out
}

pub fn new_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduling() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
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

        // timed Google tasks: open instances plus upcoming repeats, not completed ones
        let mut meta = std::collections::HashMap::new();
        meta.insert(series_key("L", "Check"), TaskMeta { minute: Some(495), rrule: Some("RRULE:FREQ=WEEKLY;BYDAY=SU,TU,FR".into()), start: Some(d(12, 6)) });
        meta.insert(series_key("L", "Bag"), TaskMeta { minute: Some(915), ..Default::default() });
        let g = |title: &str, due, done| GTask { list: "L".into(), title: title.into(), due: Some(due), done, ..Default::default() };
        let gt = vec![g("Check", d(12, 6), true), g("Bag", d(12, 12), false), g("Bag ", d(12, 5), true)];
        let mut occ = timed_occurrences(&meta, &gt, d(12, 6), d(12, 12));
        occ.sort();
        let got: Vec<(&str, NaiveDate)> = occ.iter().map(|o| (o.1.as_str(), o.2)).collect();
        assert_eq!(got, vec![("Bag", d(12, 12)), ("Check", d(12, 8)), ("Check", d(12, 11))]);
    }
}
