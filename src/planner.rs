//! Day planner: turns "what I want to do" (activities with hours, priority and a preferred time
//! of day) into sessions for one or more days, around events already in the calendar.
//! The UI is in `planui.rs`; this file is the pure scheduler plus its saved settings.
//!
//! Hours can be per day, a total spread over the range, or "fill" (share whatever is left,
//! by priority). When there isn't room, lower priorities lose time first.

use crate::config;
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

/// Grid size in minutes.
const SLOT: i64 = 15;

/// Private extended property that marks events the planner created (same as the old
/// Python Day Planner, so its events are recognized too).
pub const TAG: &str = "dayplanner";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Hours every day.
    #[default]
    Day,
    /// Hours in total over the range.
    Total,
    /// Whatever time is left, shared by priority (hours, if set, cap it per day).
    Fill,
}

impl Mode {
    pub const ALL: [(Mode, &'static str); 3] = [(Mode::Day, "Per day"), (Mode::Total, "Total"), (Mode::Fill, "Fill free time")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum When {
    #[default]
    Any,
    Morning,
    Afternoon,
    Evening,
}

impl When {
    pub const ALL: [(When, &'static str); 4] = [(When::Any, "Any time"), (When::Morning, "Morning"), (When::Afternoon, "Afternoon"), (When::Evening, "Evening")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
    /// Minutes since the day's midnight (may run past 24:00 for late-night windows).
    fn window(self) -> (i64, i64) {
        match self {
            When::Any => (0, 2880),
            When::Morning => (0, 720),
            When::Afternoon => (720, 1020),
            When::Evening => (1020, 2880),
        }
    }
}

/// Notifications for the planned sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Remind {
    /// When each session starts.
    #[default]
    Start,
    /// The calendar's default reminders.
    Default,
    None,
}

impl Remind {
    pub const ALL: [(Remind, &'static str); 3] = [(Remind::Start, "When each starts"), (Remind::Default, "Calendar default"), (Remind::None, "No notifications")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
    /// The event's `reminders` JSON.
    pub fn json(self) -> serde_json::Value {
        match self {
            Remind::Start => serde_json::json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": 0 }] }),
            Remind::Default => serde_json::json!({ "useDefault": true }),
            Remind::None => serde_json::json!({ "useDefault": false, "overrides": [] }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Activity {
    pub name: String,
    pub hours: f64,
    pub mode: Mode,
    /// 1 (low) … 5 (top)
    pub prio: u8,
    pub when: When,
    /// Session length in minutes; 0 = the general setting.
    pub block: u32,
    /// Google event color id "1"…"11".
    pub color: String,
}

impl Default for Activity {
    fn default() -> Self {
        Self { name: String::new(), hours: 1.0, mode: Mode::Day, prio: 3, when: When::Any, block: 0, color: "7".into() }
    }
}

/// Saved planner settings (`%APPDATA%\gcal-rs\planner.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanSettings {
    pub days: u32,
    /// Minutes since midnight. An end at or before the start means past midnight.
    pub day_start: u32,
    pub day_end: u32,
    /// Most minutes to plan per day.
    pub max_day: u32,
    /// Default session length (minutes).
    pub block: u32,
    /// Break between sessions and around events (minutes).
    pub brk: u32,
    /// Spread sessions out instead of packing them early.
    pub spread: bool,
    /// Plan around events already in the calendar.
    pub avoid: bool,
    /// Replace events the planner added before in the same range.
    pub replace: bool,
    /// Calendar to add to (None = primary).
    pub calendar: Option<String>,
    pub remind: Remind,
    pub acts: Vec<Activity>,
}

impl Default for PlanSettings {
    fn default() -> Self {
        let a = |name: &str, hours, mode, prio, when, block, color: &str| Activity { name: name.into(), hours, mode, prio, when, block, color: color.into() };
        Self {
            days: 1,
            day_start: 9 * 60,
            day_end: 23 * 60,
            max_day: 8 * 60,
            block: 60,
            brk: 15,
            spread: false,
            avoid: true,
            replace: true,
            calendar: None,
            remind: Remind::Start,
            acts: vec![
                a("Study", 3.0, Mode::Day, 5, When::Morning, 0, "9"),
                a("Exercise", 1.0, Mode::Day, 4, When::Any, 0, "2"),
                a("Draw", 4.0, Mode::Total, 3, When::Afternoon, 0, "6"),
                a("Gaming", 0.0, Mode::Fill, 2, When::Evening, 90, "3"),
            ],
        }
    }
}

impl PlanSettings {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("planner.json")
    }
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if std::env::args().any(|a| a == "--demo") {
            return;
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            config::write_atomic(&Self::path(), s);
        }
    }
    /// The day's end in minutes, past 24:00 if it wraps.
    pub fn end_min(&self) -> i64 {
        let (s, e) = (self.day_start as i64, self.day_end as i64);
        if e <= s { e + 1440 } else { e }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// Index into `PlanSettings::acts`.
    pub act: usize,
    pub title: String,
    pub color: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
}

#[derive(Clone, Debug, Default)]
pub struct DayPlan {
    pub day: NaiveDate,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub busy: Vec<(NaiveDateTime, NaiveDateTime)>,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub from: NaiveDate,
    pub days: Vec<DayPlan>,
    pub sessions: Vec<Session>,
    /// What didn't fit.
    pub notes: Vec<String>,
}

pub fn fmt_h(m: i64) -> String {
    let (h, r) = (m / 60, m % 60);
    match (h, r) {
        (0, r) => format!("{r}m"),
        (h, 0) => format!("{h}h"),
        (h, r) => format!("{h}h {r}m"),
    }
}

fn r15(m: f64) -> i64 {
    (m / SLOT as f64).round() as i64 * SLOT
}

struct Act<'a> {
    i: usize,
    a: &'a Activity,
    prio: i64,
    /// Session length in slots.
    blk: i64,
}

/// Builds the schedule. `busy` = local times of events to plan around; slots before `now` are skipped.
pub fn plan(cfg: &PlanSettings, from: NaiveDate, busy: &[(NaiveDateTime, NaiveDateTime)], now: NaiveDateTime) -> Plan {
    let ds = cfg.day_start as i64;
    let de = cfg.end_min();
    let brk = (cfg.brk as i64 + SLOT - 1) / SLOT;
    let n = ((de - ds) / SLOT).max(0) as usize;
    let lst: Vec<Act> = cfg
        .acts
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.name.trim().is_empty())
        .map(|(i, a)| {
            let blk = if a.block > 0 { a.block } else { cfg.block.max(SLOT as u32) };
            Act { i, a, prio: a.prio.clamp(1, 5) as i64, blk: ((blk as f64 / SLOT as f64).round() as i64).max(1) }
        })
        .collect();
    let na = cfg.acts.len();
    let mut total_left: Vec<i64> = cfg.acts.iter().map(|a| (a.hours * 60.0).round() as i64).collect();
    let mut done = vec![0i64; na];
    let mut wanted = vec![0i64; na];
    let mut out = Plan { from, ..Default::default() };

    for di in 0..cfg.days as i64 {
        let day = from + Duration::days(di);
        let t0 = day.and_hms_opt(0, 0, 0).unwrap_or_default() + Duration::minutes(ds);
        let slot_time = |s: i64| t0 + Duration::minutes(s * SLOT);
        let mut blocked = vec![false; n];
        for (s, b) in blocked.iter_mut().enumerate() {
            if slot_time(s as i64) < now {
                *b = true;
            }
        }
        let mut day_busy = vec![];
        for (bs, be) in busy {
            let a = ((*bs - t0).num_seconds() as f64 / 60.0 / SLOT as f64).floor() as i64;
            let z = ((*be - t0).num_seconds() as f64 / 60.0 / SLOT as f64).ceil() as i64;
            if z <= 0 || a >= n as i64 {
                continue;
            }
            day_busy.push((slot_time(a.max(0)), slot_time(z.min(n as i64))));
            for s in (a - brk).max(0)..(z + brk).min(n as i64) {
                blocked[s as usize] = true;
            }
        }
        let free_min = blocked.iter().filter(|b| !**b).count() as i64 * SLOT;

        // ---- how much of each activity today
        let days_left = cfg.days as i64 - di;
        let mut demand = vec![0i64; na];
        for a in &lst {
            match a.a.mode {
                Mode::Day => {
                    demand[a.i] = r15(a.a.hours * 60.0);
                    wanted[a.i] += demand[a.i];
                }
                Mode::Total => {
                    let tl = total_left[a.i];
                    let per = ((tl as f64 / days_left as f64 / 30.0).ceil() as i64) * 30;
                    demand[a.i] = tl.max(0).min(per);
                }
                Mode::Fill => {}
            }
        }
        let fits = |budget: i64, blk_min: i64| -> i64 {
            if budget <= 0 {
                return 0;
            }
            let unit = blk_min + brk * SLOT;
            let (full, rem) = (budget / unit, budget % unit);
            full * blk_min + (rem.min(blk_min) / SLOT) * SLOT
        };
        let mut budget = free_min + brk * SLOT;
        let mut plan_left = cfg.max_day as i64;
        let mut grant = vec![0i64; na];
        let mut fixed: Vec<&Act> = lst.iter().filter(|a| a.a.mode != Mode::Fill).collect();
        fixed.sort_by_key(|a| -a.prio);
        for a in fixed {
            let g = demand[a.i].min(plan_left).min(fits(budget, a.blk * SLOT));
            grant[a.i] = g;
            plan_left -= g;
            budget -= g + ((g + a.blk * SLOT - 1) / (a.blk * SLOT)) * brk * SLOT;
        }
        let fill: Vec<&Act> = lst.iter().filter(|a| a.a.mode == Mode::Fill).collect();
        let w_sum = fill.iter().map(|a| a.prio).sum::<i64>().max(1);
        let pool = plan_left.min(budget.max(0));
        for a in fill {
            let mut g = ((pool as f64 * a.prio as f64 / w_sum as f64 / SLOT as f64) as i64) * SLOT;
            if a.a.hours > 0.0 {
                g = g.min(r15(a.a.hours * 60.0)); // hours on a Fill row = cap
            }
            grant[a.i] = g.min(fits(budget, a.blk * SLOT));
        }

        // ---- split into sessions, interleave round-robin by priority
        let mut queues: Vec<std::collections::VecDeque<(usize, i64)>> = vec![];
        for (k, a) in lst.iter().enumerate() {
            let mut q: Vec<(usize, i64)> = vec![];
            let mut left = grant[a.i] / SLOT;
            while left > 0 {
                let ln = a.blk.min(left);
                q.push((k, ln));
                left -= ln;
            }
            if q.len() > 1 && q[q.len() - 1].1 < 2 {
                // no 15-minute crumbs
                let last = q.pop().map_or(0, |x| x.1);
                if let Some(prev) = q.last_mut() {
                    prev.1 += last;
                }
            }
            queues.push(q.into());
        }
        let mut order = vec![];
        while queues.iter().any(|q| !q.is_empty()) {
            let mut idx: Vec<usize> = (0..queues.len()).filter(|i| !queues[*i].is_empty()).collect();
            idx.sort_by_key(|i| -lst[queues[*i][0].0].prio);
            for i in idx {
                if let Some(x) = queues[i].pop_front() {
                    order.push(x);
                }
            }
        }

        // ---- place
        let ni = n as i64;
        let can_place = |blocked: &[bool], s: i64, ln: i64| s + ln <= ni && !blocked[s as usize..(s + ln) as usize].iter().any(|b| *b);
        let score = |blocked: &[bool], s: i64, ln: i64| {
            let (mut b, mut f) = (0, 0);
            while s - b - 1 >= 0 && !blocked[(s - b - 1) as usize] {
                b += 1;
            }
            while s + ln + f < ni && !blocked[(s + ln + f) as usize] {
                f += 1;
            }
            b.min(f)
        };
        let find = |blocked: &[bool], ln: i64, win: (i64, i64)| -> i64 {
            let (mut best, mut best_sc) = (-1, -1);
            for s in 0..=(ni - ln) {
                let m = ds + s * SLOT;
                if m < win.0 || m >= win.1 || !can_place(blocked, s, ln) {
                    continue;
                }
                if !cfg.spread {
                    return s;
                }
                let sc = score(blocked, s, ln);
                if sc > best_sc {
                    best = s;
                    best_sc = sc;
                }
            }
            best
        };
        let mut placed: Vec<(usize, i64, i64)> = vec![];
        for (k, ln) in order {
            let mut l = ln;
            let s = loop {
                // shrink the session if it doesn't fit anywhere
                let mut s = find(&blocked, l, lst[k].a.when.window());
                if s < 0 {
                    s = find(&blocked, l, When::Any.window());
                }
                if s >= 0 || l <= 2 {
                    break s;
                }
                l -= 1;
            };
            if s < 0 {
                continue;
            }
            for x in (s - brk).max(0)..(s + l + brk).min(ni) {
                blocked[x as usize] = true;
            }
            placed.push((k, s, l));
        }
        placed.sort_by_key(|p| p.1);
        let mut merged: Vec<(usize, i64, i64)> = vec![];
        for p in placed {
            // join back-to-back sessions of the same activity (break = 0)
            match merged.last_mut() {
                Some(m) if m.0 == p.0 && m.1 + m.2 == p.1 => m.2 += p.2,
                _ => merged.push(p),
            }
        }
        for (k, s, ln) in merged {
            let a = &lst[k];
            done[a.i] += ln * SLOT;
            if a.a.mode == Mode::Total {
                total_left[a.i] -= ln * SLOT;
            }
            out.sessions.push(Session {
                act: a.i,
                title: a.a.name.trim().to_string(),
                color: a.a.color.clone(),
                start: slot_time(s),
                end: slot_time(s + ln),
            });
        }
        out.days.push(DayPlan { day, start: t0, end: slot_time(ni), busy: day_busy });
    }

    for a in &lst {
        let name = a.a.name.trim();
        if a.a.mode == Mode::Day && done[a.i] < wanted[a.i] {
            out.notes.push(format!("{name}: fit {} of {} requested.", fmt_h(done[a.i]), fmt_h(wanted[a.i])));
        }
        if a.a.mode == Mode::Total && total_left[a.i] > 0 {
            out.notes.push(format!("{name}: fit {} of {} total.", fmt_h(done[a.i]), fmt_h((a.a.hours * 60.0).round() as i64)));
        }
    }
    if out.sessions.is_empty() {
        out.notes.push("Nothing could be scheduled. Try a wider time window or more days.".into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same inputs as the Python Day Planner; the expected lists are its output.
    #[test]
    fn matches_python_planner() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let t = |day, h, m| d(12, day).and_hms_opt(h, m, 0).unwrap();
        let busy = [(t(8, 13, 0), t(8, 14, 0)), (t(9, 18, 30), t(9, 20, 0))];
        let fmt = |p: &Plan| -> Vec<String> {
            p.sessions.iter().map(|s| format!("{} {} {}", s.title, s.start.format("%m-%d %H:%M"), s.end.format("%H:%M"))).collect()
        };
        let mut cfg = PlanSettings { days: 3, ..Default::default() };
        let p = plan(&cfg, d(12, 8), &busy, t(8, 10, 7));
        let want = [
            "Study 12-08 10:15 11:15", "Exercise 12-08 11:30 12:30", "Draw 12-08 14:15 15:15", "Study 12-08 15:30 16:30",
            "Gaming 12-08 17:00 18:30", "Draw 12-08 18:45 19:15", "Gaming 12-08 19:30 20:30", "Study 12-08 20:45 21:45",
            "Study 12-09 09:00 10:00", "Exercise 12-09 10:15 11:15", "Draw 12-09 12:00 13:00", "Study 12-09 13:15 14:15",
            "Draw 12-09 14:30 15:00", "Study 12-09 15:15 16:15", "Gaming 12-09 17:00 18:00", "Gaming 12-09 20:15 21:45",
            "Study 12-10 09:00 10:00", "Exercise 12-10 10:15 11:15", "Draw 12-10 12:00 13:00", "Study 12-10 13:15 14:15",
            "Study 12-10 14:30 15:30", "Gaming 12-10 17:00 18:30", "Gaming 12-10 18:45 20:15",
        ];
        assert_eq!(fmt(&p), want);
        assert!(p.notes.is_empty());

        cfg.spread = true;
        let p = plan(&cfg, d(12, 8), &busy, t(8, 10, 7));
        let want = [
            "Study 12-08 11:00 12:00", "Draw 12-08 12:15 12:45", "Study 12-08 14:15 15:15", "Draw 12-08 15:30 16:30",
            "Study 12-08 16:45 17:45", "Exercise 12-08 18:00 19:00", "Gaming 12-08 20:15 21:45", "Gaming 12-08 22:00 23:00",
            "Study 12-09 09:00 09:30", "Study 12-09 09:45 10:45", "Study 12-09 11:45 12:45", "Draw 12-09 13:30 14:00",
            "Exercise 12-09 15:00 16:00", "Draw 12-09 16:45 17:45", "Gaming 12-09 20:45 22:15", "Gaming 12-09 22:30 23:00",
            "Study 12-10 09:45 10:45", "Study 12-10 11:45 12:45", "Study 12-10 13:00 14:00", "Draw 12-10 14:30 15:30",
            "Gaming 12-10 15:45 17:15", "Exercise 12-10 17:30 18:30", "Gaming 12-10 20:00 21:30",
        ];
        assert_eq!(fmt(&p), want);
        assert_eq!(p.notes, vec!["Study: fit 8h 30m of 9h requested.".to_string()]);
    }
}
