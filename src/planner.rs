//! Day planner: turns a list of things you like to do into sessions for one or more days,
//! around events already in the calendar. Every day gets a different mix: how often each
//! activity comes up, how long it runs and in what order are rolled at random (from a seed, so
//! "Shuffle" gives a new plan and the same seed gives the same plan).
//! The UI is in `planui.rs`; this file is the pure scheduler plus its saved settings.

use crate::config;
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

/// Grid size in minutes.
const SLOT: i64 = 15;

/// Private extended property that marks events the planner created (same as the old
/// Python Day Planner, so its events are recognized too).
pub const TAG: &str = "dayplanner";

/// How often an activity comes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Often {
    #[default]
    Daily,
    Most,
    Some,
    Rare,
}

impl Often {
    pub const ALL: [(Often, &'static str); 4] = [(Often::Daily, "Every day"), (Often::Most, "Most days"), (Often::Some, "Some days"), (Often::Rare, "Now and then")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
    /// Share of days it comes up on.
    fn chance(self) -> f64 {
        match self {
            Often::Daily => 1.0,
            Often::Most => 0.7,
            Often::Some => 0.4,
            Often::Rare => 0.2,
        }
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
    /// About how long, on a day it comes up.
    pub hours: f64,
    pub often: Often,
    pub when: When,
    /// Google event color id "1"…"11".
    pub color: String,
    /// Optional "pick one of" list, comma separated (e.g. different games): each session is
    /// one of them, so the days don't all look the same.
    pub options: String,
    /// Planner settings from before 0.3 (per day / total / fill); only read, to convert them.
    #[serde(skip_serializing)]
    pub(crate) mode: Option<String>,
}

impl Default for Activity {
    fn default() -> Self {
        Self { name: String::new(), hours: 1.0, often: Often::Daily, when: When::Any, color: "7".into(), options: String::new(), mode: None }
    }
}

impl Activity {
    pub fn new(name: &str, hours: f64, often: Often, when: When, color: &str) -> Self {
        Self { name: name.into(), hours, often, when, color: color.into(), ..Default::default() }
    }
    /// The "pick one of" entries.
    pub fn choices(&self) -> Vec<String> {
        self.options.split([',', '\n', ';']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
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
    /// Session length (minutes).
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
    /// Vary how long each activity runs and the order (off: exactly the hours given).
    pub vary: bool,
    pub acts: Vec<Activity>,
}

impl Default for PlanSettings {
    fn default() -> Self {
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
            vary: true,
            acts: vec![
                Activity::new("Study", 2.0, Often::Daily, When::Morning, "9"),
                Activity::new("Exercise", 1.0, Often::Most, When::Any, "2"),
                Activity::new("Draw", 1.5, Often::Some, When::Afternoon, "6"),
                Activity::new("Gaming", 1.5, Often::Most, When::Evening, "3"),
            ],
        }
    }
}

impl PlanSettings {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("planner.json")
    }
    pub fn load() -> Self {
        let mut s: Self = std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        s.upgrade();
        s
    }
    /// Converts activities saved by the old planner (per day / total / fill + priority).
    fn upgrade(&mut self) {
        let days = self.days.max(1) as f64;
        for a in &mut self.acts {
            match a.mode.take().as_deref() {
                Some("total") => {
                    a.hours = (a.hours / days).max(0.5);
                    a.often = Often::Some;
                }
                Some("fill") => {
                    if a.hours <= 0.0 {
                        a.hours = 1.5;
                    }
                    a.often = Often::Most;
                }
                _ => {}
            }
            if a.hours <= 0.0 {
                a.hours = 1.0;
            }
        }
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

/// Small seeded random numbers (xorshift), so a plan can be rolled again exactly.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    /// 0.0 ≤ x < 1.0
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.f()
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}

/// A fresh seed for "Shuffle".
pub fn new_seed() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

/// Which days (of `n`) an activity comes up on.
fn pick_days(often: Often, n: usize, rng: &mut Rng) -> Vec<bool> {
    let p = often.chance();
    if p >= 1.0 {
        return vec![true; n];
    }
    let want = n as f64 * p;
    if want < 1.0 {
        // short plans: a coin toss per day (but never on every single day)
        let mut v: Vec<bool> = (0..n).map(|_| rng.f() < p).collect();
        if n > 1 && v.iter().all(|x| *x) {
            v[rng.below(n)] = false;
        }
        return v;
    }
    // longer plans: about the right number of days, picked at random
    let k = want.round() as usize;
    let mut idx: Vec<usize> = (0..n).collect();
    rng.shuffle(&mut idx);
    let mut v = vec![false; n];
    for i in idx.into_iter().take(k) {
        v[i] = true;
    }
    v
}

/// Builds the schedule. `busy` = local times of events to plan around; slots before `now` are
/// skipped. The same `seed` gives the same plan.
pub fn plan(cfg: &PlanSettings, from: NaiveDate, busy: &[(NaiveDateTime, NaiveDateTime)], now: NaiveDateTime, seed: u64) -> Plan {
    let mut rng = Rng::new(seed);
    let ds = cfg.day_start as i64;
    let de = cfg.end_min();
    let brk = (cfg.brk as i64 + SLOT - 1) / SLOT;
    let blk = ((cfg.block.max(SLOT as u32) as f64 / SLOT as f64).round() as i64).max(1);
    let n = ((de - ds) / SLOT).max(0) as usize;
    let ndays = cfg.days.max(1) as usize;
    let acts: Vec<(usize, &Activity)> = cfg.acts.iter().enumerate().filter(|(_, a)| !a.name.trim().is_empty() && a.hours > 0.0).collect();
    let on_days: Vec<Vec<bool>> = acts.iter().map(|(_, a)| pick_days(a.often, ndays, &mut rng)).collect();
    // "pick one of": a shuffled deck per activity, so every option comes up before any repeats
    let mut decks: Vec<(Vec<String>, usize)> = acts
        .iter()
        .map(|(_, a)| {
            let mut c = a.choices();
            if cfg.vary {
                rng.shuffle(&mut c);
            }
            (c, 0)
        })
        .collect();
    let mut out = Plan { from, ..Default::default() };
    let mut short: Vec<(i64, i64)> = vec![(0, 0); cfg.acts.len()]; // (wanted, got) for "every day" ones

    for di in 0..ndays {
        let day = from + Duration::days(di as i64);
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
        let free = blocked.iter().filter(|b| !**b).count() as i64 * SLOT;

        // ---- how much of each activity today (some days fuller than others)
        let mood = if cfg.vary { rng.range(0.7, 1.3) } else { 1.0 };
        let mut amount: Vec<i64> = acts
            .iter()
            .enumerate()
            .map(|(k, (_, a))| {
                if !on_days[k][di] {
                    return 0;
                }
                let f = if cfg.vary { mood * rng.range(0.6, 1.4) } else { 1.0 };
                r15(a.hours * 60.0 * f).max(2 * SLOT).min(r15(a.hours * 60.0).max(2 * SLOT) * 2)
            })
            .collect();
        // fit the day: at most `max_day`, and leave room for the breaks
        let sessions: i64 = amount.iter().map(|m| (m + blk * SLOT - 1) / (blk * SLOT)).sum();
        let cap = (cfg.max_day as i64).min(free - sessions * brk * SLOT).max(0);
        let sum: i64 = amount.iter().sum();
        if sum > cap {
            let k = cap as f64 / sum as f64;
            for m in &mut amount {
                *m = ((*m as f64 * k / SLOT as f64).floor() as i64) * SLOT;
                if *m < 2 * SLOT {
                    *m = 0;
                }
            }
        }

        // ---- split into sessions and mix them
        let mut queues: Vec<std::collections::VecDeque<i64>> = amount
            .iter()
            .map(|m| {
                let mut q = vec![];
                let mut left = m / SLOT;
                while left > 0 {
                    let ln = blk.min(left);
                    q.push(ln);
                    left -= ln;
                }
                if q.len() > 1 && q[q.len() - 1] < 2 {
                    // no 15-minute crumbs
                    let last = q.pop().unwrap_or(0);
                    if let Some(prev) = q.last_mut() {
                        *prev += last;
                    }
                }
                q.into()
            })
            .collect();
        let mut order: Vec<(usize, i64)> = vec![];
        while queues.iter().any(|q| !q.is_empty()) {
            let mut idx: Vec<usize> = (0..queues.len()).filter(|i| !queues[*i].is_empty()).collect();
            if cfg.vary {
                rng.shuffle(&mut idx);
            }
            for i in idx {
                if let Some(ln) = queues[i].pop_front() {
                    order.push((i, ln));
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
                let mut s = find(&blocked, l, acts[k].1.when.window());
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
                Some(m) if m.0 == p.0 && m.1 + m.2 == p.1 && decks[p.0].0.is_empty() => m.2 += p.2,
                _ => merged.push(p),
            }
        }
        let mut got = vec![0i64; acts.len()];
        for (k, s, ln) in merged {
            let (i, a) = acts[k];
            got[k] += ln * SLOT;
            let (deck, next) = &mut decks[k];
            let title = if deck.is_empty() {
                a.name.trim().to_string()
            } else {
                if *next >= deck.len() {
                    // went through them all: shuffle again (without repeating the last one first)
                    let last = deck.last().cloned();
                    if cfg.vary {
                        rng.shuffle(deck);
                        if deck.len() > 1 && deck.first() == last.as_ref() {
                            deck.swap(0, 1);
                        }
                    }
                    *next = 0;
                }
                *next += 1;
                deck[*next - 1].clone()
            };
            out.sessions.push(Session { act: i, title, color: a.color.clone(), start: slot_time(s), end: slot_time(s + ln) });
        }
        for (k, (i, a)) in acts.iter().enumerate() {
            if a.often == Often::Daily && !cfg.vary {
                short[*i].0 += r15(a.hours * 60.0);
                short[*i].1 += got[k];
            }
        }
        out.days.push(DayPlan { day, start: t0, end: slot_time(ni), busy: day_busy });
    }

    for (i, a) in cfg.acts.iter().enumerate() {
        let (want, got) = short[i];
        if got < want {
            out.notes.push(format!("{}: fit {} of {}.", a.name.trim(), fmt_h(got), fmt_h(want)));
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

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }
    fn t(day: u32, h: u32, m: u32) -> NaiveDateTime {
        d(day).and_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn plans_fit_and_differ() {
        let busy = [(t(8, 13, 0), t(8, 14, 0)), (t(9, 18, 30), t(9, 20, 0))];
        let mut cfg = PlanSettings { days: 7, ..Default::default() };
        cfg.acts[3].options = "Racing, Puzzle, Shooter".into();
        let p = plan(&cfg, d(8), &busy, t(8, 10, 7), 42);
        // same seed, same plan; another seed, another plan
        assert_eq!(p.sessions, plan(&cfg, d(8), &busy, t(8, 10, 7), 42).sessions);
        assert_ne!(p.sessions, plan(&cfg, d(8), &busy, t(8, 10, 7), 43).sessions);
        let mut s = p.sessions.clone();
        s.sort_by_key(|x| x.start);
        for w in s.windows(2) {
            assert!(w[0].end <= w[1].start, "overlap: {:?}", w);
        }
        for x in &s {
            assert!(x.start >= t(8, 10, 7));
            assert!(busy.iter().all(|(a, b)| x.end <= *a || x.start >= *b), "over an event: {x:?}");
            let day_start = x.start.date().and_hms_opt(9, 0, 0).unwrap();
            assert!(x.start >= day_start && x.end <= day_start + Duration::hours(14));
        }
        // "every day" ones come up every day; the others don't
        for di in 0..7 {
            let day = d(8 + di);
            let on = |act| s.iter().any(|x| x.act == act && x.start.date() == day);
            assert!(on(0), "Study missing on {day}");
            let total: i64 = s.iter().filter(|x| x.start.date() == day).map(|x| (x.end - x.start).num_minutes()).sum();
            assert!(total <= cfg.max_day as i64);
        }
        let draw_days = (0..7).filter(|di| s.iter().any(|x| x.act == 2 && x.start.date() == d(8 + di))).count();
        assert!(draw_days > 0 && draw_days < 7, "Draw on {draw_days} days");
        // games: every option shows up, titles come from the list
        let games: Vec<&str> = s.iter().filter(|x| x.act == 3).map(|x| x.title.as_str()).collect();
        for g in ["Racing", "Puzzle", "Shooter"] {
            assert!(games.contains(&g), "{g} never planned: {games:?}");
        }
        assert!(games.iter().all(|g| ["Racing", "Puzzle", "Shooter"].contains(g)));
    }

    #[test]
    fn exact_when_not_varied() {
        let cfg = PlanSettings {
            days: 2,
            vary: false,
            acts: vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("Read", 1.0, Often::Daily, When::Any, "5")],
            ..Default::default()
        };
        let p = plan(&cfg, d(8), &[], t(1, 0, 0), 1);
        let mins = |act| p.sessions.iter().filter(|x| x.act == act).map(|x| (x.end - x.start).num_minutes()).sum::<i64>();
        assert_eq!((mins(0), mins(1)), (240, 120));
        assert!(p.notes.is_empty());
    }

    #[test]
    fn old_settings_convert() {
        let json = r#"{"days":2,"acts":[{"name":"Draw","hours":4.0,"mode":"total","prio":3},{"name":"Gaming","hours":0.0,"mode":"fill"}]}"#;
        let mut s: PlanSettings = serde_json::from_str(json).unwrap();
        s.upgrade();
        assert_eq!((s.acts[0].hours, s.acts[0].often), (2.0, Often::Some));
        assert_eq!((s.acts[1].hours, s.acts[1].often), (1.5, Often::Most));
        assert!(!serde_json::to_string(&s).unwrap().contains("mode"));
    }
}
