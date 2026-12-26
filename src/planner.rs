//! Day planner: turns a list of things you like to do into sessions for one or more days,
//! around events already in the calendar. Every day gets a different mix: how often each
//! activity comes up, how long it runs and in what order are rolled at random (from a seed, so
//! "Shuffle" gives a new plan and the same seed gives the same plan).
//! The UI is in `planui.rs`; this file is the pure scheduler plus its saved settings.

use crate::config;
use crate::remind::Notify;
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// Sessions start and end on multiples of this many minutes…
pub const STEP: i64 = 5;
/// …but on quarter hours when the session and break lengths allow it.
const QUARTER: i64 = 15;
/// The least that's worth planning of something (minutes), unless it's set to be shorter.
const LEAST: i64 = 30;
/// "At 13:00" means as close to it as possible, but no further off than this many minutes.
const AROUND: i64 = 120;
/// The longest plan.
pub const MAX_DAYS: u32 = 62;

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
    /// On the weekdays in `Activity::weekdays`.
    Days,
}

impl Often {
    pub const ALL: [(Often, &'static str); 5] =
        [(Often::Daily, "Every day"), (Often::Most, "Most days"), (Often::Some, "Some days"), (Often::Rare, "Now and then"), (Often::Days, "On set days")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
    /// Share of days it comes up on.
    fn chance(self) -> f64 {
        match self {
            Often::Daily | Often::Days => 1.0,
            Often::Most => 0.7,
            Often::Some => 0.4,
            Often::Rare => 0.2,
        }
    }
    /// What is left out first when a day is too full (the highest).
    fn rank(self) -> u8 {
        match self {
            Often::Daily | Often::Days => 0,
            Often::Most => 1,
            Often::Some => 2,
            Often::Rare => 3,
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
    /// At `Activity::at` (or as close to it as possible), always for its full length: meals
    /// and the like.
    At,
}

impl When {
    pub const ALL: [(When, &'static str); 5] =
        [(When::Any, "Any time"), (When::Morning, "Morning"), (When::Afternoon, "Afternoon"), (When::Evening, "Evening"), (When::At, "At a set time")];
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map(|m| m.1).unwrap_or("")
    }
    /// When a session may start, in minutes since the day's midnight (may run past 24:00 for
    /// late-night windows).
    fn window(self) -> (i64, i64) {
        match self {
            When::Any | When::At => (0, 2880),
            When::Morning => (0, 720),
            When::Afternoon => (720, 1020),
            When::Evening => (1020, 2880),
        }
    }
}

/// All seven weekdays (bit 0 is Sunday).
pub const ALL_WEEK: u8 = 0x7f;

pub fn has_weekday(mask: u8, d: NaiveDate) -> bool {
    mask & (1 << d.weekday().num_days_from_sunday()) != 0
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
    /// The days for `Often::Days` (bit 0 is Sunday).
    pub weekdays: u8,
    /// The time for `When::At` (minutes since midnight).
    pub at: u32,
    /// One long session instead of several.
    pub whole: bool,
    /// Kept in the list but not planned.
    pub off: bool,
    /// Names this activity while the app runs (0: not numbered yet, see `PlanSettings::number`).
    #[serde(skip)]
    pub id: u32,
    /// Planner settings from before 0.3 (per day / total / fill); only read, to convert them.
    #[serde(skip_serializing)]
    pub(crate) mode: Option<String>,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            name: String::new(),
            hours: 1.0,
            often: Often::Daily,
            when: When::Any,
            color: "7".into(),
            options: String::new(),
            weekdays: ALL_WEEK,
            at: 13 * 60,
            whole: false,
            off: false,
            id: 0,
            mode: None,
        }
    }
}

impl Activity {
    pub fn new(name: &str, hours: f64, often: Often, when: When, color: &str) -> Self {
        Self { name: name.into(), hours, often, when, color: color.into(), ..Default::default() }
    }
    /// The "pick one of" entries.
    pub fn choices(&self) -> Vec<String> {
        let mut v: Vec<String> = vec![];
        for s in self.options.split([',', '\n', ';']).map(str::trim) {
            if !s.is_empty() && !v.iter().any(|x| x == s) {
                v.push(s.into());
            }
        }
        v
    }
    /// Can be planned: named and switched on.
    pub fn ready(&self) -> bool {
        !self.off && !self.name.trim().is_empty() && self.hours > 0.0
    }
    /// Its length in minutes.
    pub fn minutes(&self) -> i64 {
        (self.hours * 60.0).round() as i64
    }
    /// An event with this title is one of this activity's sessions.
    pub fn owns(&self, title: &str) -> bool {
        let t = title.trim().to_lowercase();
        t == self.name.trim().to_lowercase() || self.choices().iter().any(|c| c.to_lowercase() == t)
    }
}

/// Saved planner settings (`%APPDATA%\gcal-rs\planner.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanSettings {
    pub days: u32,
    /// Weekdays to plan (bit 0 is Sunday).
    pub weekdays: u8,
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
    /// Plan around tasks that have a time, too.
    pub tasks: bool,
    /// Replace events the planner added before in the same range.
    pub replace: bool,
    /// Calendar to add to (None = primary).
    pub calendar: Option<String>,
    /// Which notifications the sessions get.
    pub notify: Notify,
    /// The ones that the last added plan has.
    pub notified: Option<Notify>,
    /// From before they could be mixed ("start", "default" or "none"); only read, to convert it.
    #[serde(skip_serializing)]
    pub(crate) remind: Option<String>,
    /// Vary how long each activity runs and the order (off: exactly the hours given).
    pub vary: bool,
    /// The limit per day for which the "it doesn't all fit" note was closed.
    pub limit_ok: u32,
    /// The hint about moving sessions was used.
    pub hint_done: bool,
    /// What the last added plan was rolled with, so planning again starts from something like it.
    pub seed: u64,
    pub acts: Vec<Activity>,
}

impl Default for PlanSettings {
    fn default() -> Self {
        let mut s = Self {
            days: 1,
            weekdays: ALL_WEEK,
            day_start: 9 * 60,
            day_end: 23 * 60,
            max_day: 8 * 60,
            block: 60,
            brk: 15,
            spread: false,
            avoid: true,
            tasks: true,
            replace: true,
            calendar: None,
            notify: Notify { start: true, ..Default::default() },
            notified: None,
            remind: None,
            vary: true,
            limit_ok: 0,
            hint_done: false,
            seed: 0,
            acts: vec![
                Activity::new("Study", 2.0, Often::Daily, When::Morning, "9"),
                Activity::new("Exercise", 1.0, Often::Most, When::Any, "2"),
                Activity::new("Draw", 1.5, Often::Some, When::Afternoon, "6"),
                Activity::new("Gaming", 1.5, Often::Most, When::Evening, "3"),
            ],
        };
        s.number();
        s
    }
}

impl PlanSettings {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("planner.json")
    }
    pub fn load() -> Self {
        let mut s: Self = crate::config::read_settings(&Self::path());
        s.upgrade();
        s
    }
    /// Converts activities saved by the old planner (per day / total / fill + priority) and
    /// makes sure the rest makes sense.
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
            if a.weekdays & ALL_WEEK == 0 {
                a.weekdays = ALL_WEEK;
            }
        }
        if self.weekdays & ALL_WEEK == 0 {
            self.weekdays = ALL_WEEK;
        }
        if let Some(r) = self.remind.take() {
            self.notify = Notify { default: r == "default", start: r == "start", ..Default::default() };
        }
        self.days = self.days.clamp(1, MAX_DAYS);
        self.number();
    }
    /// Gives every activity its own `id`.
    pub fn number(&mut self) {
        let mut used = HashSet::new();
        let mut next = self.acts.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        for a in &mut self.acts {
            if a.id == 0 || !used.insert(a.id) {
                a.id = next;
                used.insert(next);
                next += 1;
            }
        }
    }
    pub fn act(&self, id: u32) -> Option<&Activity> {
        self.acts.iter().find(|a| a.id == id)
    }
    pub fn save(&self) {
        if config::demo() {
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
    /// Sessions start on multiples of this.
    pub fn grid(&self) -> i64 {
        if self.block as i64 % QUARTER == 0 && self.brk as i64 % QUARTER == 0 { QUARTER } else { STEP }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// `Activity::id`
    pub act: u32,
    pub title: String,
    pub color: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    /// Stays where it is when the plan is made again.
    pub keep: bool,
}

impl Session {
    pub fn minutes(&self) -> i64 {
        (self.end - self.start).num_minutes()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayPlan {
    pub day: NaiveDate,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    /// One of the weekdays that aren't planned.
    pub off: bool,
}

/// Why there's less of an activity than asked for (or none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It only comes up on some days, and not on these.
    NotThisTime,
    /// Its part of the day (or its set time) is over.
    Over(When),
    /// No room (left) in its part of the day.
    Full(When),
    /// Nothing free around its set time (minutes since midnight).
    TimeTaken(u32),
    /// The most to plan per day was reached.
    Limit,
    /// Its sessions were taken out by hand (see `Input::most`).
    Removed,
}

/// A day that couldn't hold everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tight {
    pub day: NaiveDate,
    /// Minutes everything on that day would take, with the lengths as they're set.
    pub asked: i64,
    /// Minutes that would fit in without the limit per day.
    pub fits: i64,
    /// It was the limit per day that cut it short, not the free time.
    pub limit: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub from: NaiveDate,
    pub days: Vec<DayPlan>,
    /// In order of time.
    pub sessions: Vec<Session>,
    /// For activities that got less than they should have: why.
    pub why: HashMap<u32, Why>,
    pub tight: Vec<Tight>,
}

/// What a plan is made from.
#[derive(Clone, Copy)]
pub struct Input<'a> {
    pub cfg: &'a PlanSettings,
    pub from: NaiveDate,
    /// Nothing is planned before this.
    pub now: NaiveDateTime,
    /// Times that are taken.
    pub busy: &'a [(NaiveDateTime, NaiveDateTime)],
    /// Planned earlier and already started: title, start, end. They count as done.
    pub done: &'a [(String, NaiveDateTime, NaiveDateTime)],
    /// Sessions that stay (only those with `keep`).
    pub keep: &'a [Session],
    pub seed: u64,
    /// Days that were shuffled on their own: their own seeds.
    pub seeds: &'a HashMap<NaiveDate, u64>,
    /// At most this many minutes of an activity (by id) on a day: what was left of it there
    /// after one of its sessions was taken out by hand.
    pub most: &'a HashMap<(u32, NaiveDate), i64>,
}

pub fn fmt_h(m: i64) -> String {
    let (h, r) = (m / 60, m % 60);
    match (h, r) {
        (0, r) => format!("{r}m"),
        (h, 0) => format!("{h}h"),
        (h, r) => format!("{h}h {r}m"),
    }
}

/// Rounds to a multiple of `step`.
fn round_to(m: f64, step: i64) -> i64 {
    (m / step as f64).round() as i64 * step
}

/// Small seeded random numbers (xorshift), so a plan can be rolled again exactly.
struct Rng(u64);

impl Rng {
    /// Numbers for one particular choice (`what`), so changing one activity doesn't change
    /// what was rolled for the others.
    fn new(seed: u64, what: [u64; 3]) -> Self {
        let mut h = seed;
        for w in what {
            // splitmix64
            h = (h ^ w).wrapping_add(0x9E37_79B9_7F4A_7C15);
            h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            h ^= h >> 31;
        }
        Rng(h | 1)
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
        if n == 0 { 0 } else { ((self.next() >> 8) % n as u64) as usize }
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Makes `new_seed` repeatable for tests: the next one.
    pub static SEED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// A fresh seed for "Shuffle".
pub fn new_seed() -> u64 {
    #[cfg(test)]
    if let Some(n) = SEED.get() {
        SEED.set(Some(n + 1));
        return Rng::new(n, [9, 9, 9]).next();
    }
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

/// The free parts of a day, in minutes since its midnight.
struct Free(Vec<(i64, i64)>);

impl Free {
    fn cut(&mut self, a: i64, b: i64) {
        if a >= b {
            return;
        }
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &(s, e) in &self.0 {
            if e <= a || s >= b {
                out.push((s, e));
                continue;
            }
            if s < a {
                out.push((s, a));
            }
            if e > b {
                out.push((b, e));
            }
        }
        self.0 = out;
    }

    fn total(&self) -> i64 {
        self.0.iter().map(|(a, b)| b - a).sum()
    }

    /// The start of a free `len` minutes as close to `target` as possible, on a multiple of
    /// `step` and inside the window `win`.
    fn near(&self, target: i64, len: i64, win: (i64, i64), step: i64) -> Option<i64> {
        let mut best: Option<i64> = None;
        for &(a, b) in &self.0 {
            let lo = (a.max(win.0) + step - 1).div_euclid(step) * step;
            let hi = (b - len).min(win.1 - 1).div_euclid(step) * step;
            if lo > hi {
                continue;
            }
            let s = round_to(target as f64, step).clamp(lo, hi);
            if best.is_none_or(|x| (s - target).abs() < (x - target).abs()) {
                best = Some(s);
            }
        }
        best
    }
}

/// How often each title came up so far, so "pick one of" goes through all of them.
#[derive(Default)]
struct Used {
    n: HashMap<(u32, String), usize>,
    last: HashMap<u32, String>,
}

impl Used {
    fn note(&mut self, act: u32, title: &str) {
        *self.n.entry((act, title.to_string())).or_default() += 1;
        self.last.insert(act, title.to_string());
    }

    /// The title of the next session of `a`: the one used least, not the same twice in a row.
    fn pick(&mut self, a: &Activity, vary: bool, rng: &mut Rng) -> String {
        let mut c = a.choices();
        if c.is_empty() {
            return a.name.trim().to_string();
        }
        if vary {
            rng.shuffle(&mut c);
        }
        let last = self.last.get(&a.id);
        let t = c.iter().min_by_key(|t| (self.n.get(&(a.id, t.to_string())).copied().unwrap_or(0), last == Some(*t))).cloned().unwrap_or_default();
        self.note(a.id, &t);
        t
    }
}

/// How many sessions of about `block` minutes `total` minutes are.
fn count(total: i64, block: i64) -> i64 {
    ((total as f64 / block.max(1) as f64).round() as i64).max(1)
}

/// Splits `total` minutes into `n` sessions.
fn split(total: i64, n: i64, step: i64) -> Vec<i64> {
    let step = if total / n < step { STEP } else { step };
    let each = total / n / step * step;
    if each < STEP {
        return vec![total];
    }
    let mut left = total - each * n;
    (0..n)
        .map(|i| {
            let more = if i == n - 1 { left } else { left.min(step) };
            left -= more;
            each + more
        })
        .collect()
}

/// Builds the schedule. The same input gives the same plan.
pub fn plan(inp: &Input) -> Plan {
    let cfg = inp.cfg;
    let acts: Vec<&Activity> = cfg.acts.iter().filter(|a| a.ready()).collect();
    let mut out = Plan { from: inp.from, ..Default::default() };
    for di in 0..cfg.days.max(1) as i64 {
        let day = inp.from + Duration::days(di);
        let at = |m: i64| day.and_hms_opt(0, 0, 0).unwrap_or_default() + Duration::minutes(m);
        out.days.push(DayPlan { day, start: at(cfg.day_start as i64), end: at(cfg.end_min()), off: cfg.days > 1 && !has_weekday(cfg.weekdays, day) });
    }
    // which days each activity comes up on
    let open: Vec<usize> = (0..out.days.len()).filter(|i| !out.days[*i].off).collect();
    let mut on = vec![vec![false; out.days.len()]; acts.len()];
    for (k, a) in acts.iter().enumerate() {
        let picked = pick_days(a.often, open.len(), &mut Rng::new(inp.seed, [1, a.id as u64, 0]));
        for (i, yes) in open.iter().zip(picked) {
            let day = out.days[*i].day;
            on[k][*i] = match (a.often, inp.seeds.get(&day)) {
                (Often::Days, _) => has_weekday(a.weekdays, day),
                (_, Some(s)) => Rng::new(*s, [1, a.id as u64, 0]).f() < a.often.chance(),
                _ => yes,
            };
        }
    }
    // kept sessions of activities that are still there, inside the planned days
    let keep: Vec<&Session> = inp
        .keep
        .iter()
        .filter(|s| s.keep && acts.iter().any(|a| a.id == s.act) && out.days.iter().any(|d| !d.off && s.start >= d.start && s.end <= d.end))
        .collect();
    let mut used = Used::default();
    keep.iter().for_each(|s| used.note(s.act, &s.title));
    for di in open {
        let on: Vec<&Activity> = acts.iter().zip(&on).filter(|(_, on)| on[di]).map(|(a, _)| *a).collect();
        let seed = *inp.seeds.get(&out.days[di].day).unwrap_or(&inp.seed);
        let day = fill_day(inp, &out.days[di], &on, &keep, seed, &mut used);
        out.sessions.extend(day.sessions);
        out.tight.extend(day.tight);
        out.why.extend(day.why);
    }
    out.sessions.extend(keep.into_iter().cloned());
    out.sessions.sort_by_key(|s| (s.start, s.end));
    for a in &acts {
        if !out.sessions.iter().any(|s| s.act == a.id) {
            out.why.entry(a.id).or_insert(Why::NotThisTime);
        }
    }
    out
}

struct Filled {
    sessions: Vec<Session>,
    why: Vec<(u32, Why)>,
    tight: Option<Tight>,
}

/// Plans one day: `acts` are the activities that come up on it.
fn fill_day(inp: &Input, d: &DayPlan, acts: &[&Activity], keep: &[&Session], seed: u64, used: &mut Used) -> Filled {
    let cfg = inp.cfg;
    let day_nr = d.day.num_days_from_ce() as u64;
    let midnight = d.day.and_hms_opt(0, 0, 0).unwrap_or_default();
    let min = |t: NaiveDateTime| (t - midnight).num_seconds() as f64 / 60.0;
    let (brk, step) = (cfg.brk as i64, cfg.grid());
    let in_day = |s: NaiveDateTime, e: NaiveDateTime| e > d.start && s < d.end;
    let now = min(inp.now).ceil() as i64;

    // ---- what's free
    let mut free = Free(vec![(cfg.day_start as i64, cfg.end_min())]);
    free.cut(i64::MIN / 2, now);
    for (s, e) in inp.busy.iter().filter(|(s, e)| in_day(*s - Duration::minutes(brk), *e + Duration::minutes(brk))) {
        free.cut(min(*s).floor() as i64 - brk, min(*e).ceil() as i64 + brk);
    }
    let kept: Vec<&&Session> = keep.iter().filter(|s| in_day(s.start, s.end)).collect();
    for s in &kept {
        free.cut(min(s.start) as i64 - brk, min(s.end) as i64 + brk);
    }

    // ---- how much of each activity today, minus what's kept or already done
    let done: Vec<_> = inp.done.iter().filter(|(_, s, e)| in_day(*s, *e)).map(|(t, s, e)| (t, (*e - *s).num_minutes())).collect();
    let had_all = kept.iter().map(|s| s.minutes()).sum::<i64>() + done.iter().map(|x| x.1).sum::<i64>();
    let least = |a: &Activity| a.minutes().min(LEAST);
    let mood = if cfg.vary { Rng::new(seed, [2, day_nr, 0]).range(0.9, 1.1) } else { 1.0 };
    let mut out = Filled { sessions: vec![], why: vec![], tight: None };
    let mut asked = had_all;
    let want: Vec<i64> = acts
        .iter()
        .map(|a| {
            if a.when != When::At && now >= a.when.window().1 {
                out.why.push((a.id, Why::Over(a.when)));
                return 0;
            }
            let full = a.minutes();
            let m = if cfg.vary && a.when != When::At && full > LEAST {
                let f = mood * Rng::new(seed, [3, a.id as u64, day_nr]).range(0.8, 1.2);
                round_to(full as f64 * f, step).max(LEAST)
            } else {
                round_to(full as f64, STEP).max(STEP)
            };
            let most = inp.most.get(&(a.id, d.day)).copied().unwrap_or(i64::MAX);
            if most < least(a).min(m) {
                out.why.push((a.id, Why::Removed));
            }
            let m = m.min(most);
            let had = kept.iter().filter(|s| s.act == a.id).map(|s| s.minutes()).sum::<i64>() + done.iter().filter(|(t, _)| a.owns(t)).map(|x| x.1).sum::<i64>();
            // a leftover crumb isn't worth a session
            if m - had < least(a).min(m) || m < least(a).min(full) {
                return 0;
            }
            asked += (full.min(most) - had).max(0);
            m - had
        })
        .collect();
    let mut left = (cfg.max_day as i64 - had_all).max(0);
    let mut placed: Vec<(&Activity, i64, i64)> = vec![];

    // ---- first the ones at a set time
    let mut set: Vec<(usize, i64)> = (0..acts.len())
        .filter(|i| acts[*i].when == When::At && want[*i] > 0)
        .map(|i| {
            let at = acts[i].at as i64;
            (i, if at < cfg.day_start as i64 && cfg.end_min() > 1440 { at + 1440 } else { at })
        })
        .collect();
    set.sort_by_key(|(_, at)| *at);
    for (i, at) in set {
        let a = acts[i];
        let full = want[i].min(left);
        if full < least(a) {
            out.why.push((a.id, Why::Limit));
            continue;
        }
        // at that very time if it's free, or else as close to it as possible (or shorter)
        let spot = [full, full * 3 / 4 / STEP * STEP, full / 2 / STEP * STEP]
            .into_iter()
            .filter(|len| *len >= least(a))
            .find_map(|len| free.near(at, len, (at - AROUND, at + AROUND + 1), STEP).map(|s| (s, len)));
        match spot {
            Some((s, len)) => {
                free.cut(s - brk, s + len + brk);
                placed.push((a, s, len));
                left -= len;
            }
            None if now > at + AROUND => out.why.push((a.id, Why::Over(When::At))),
            None => out.why.push((a.id, Why::TimeTaken(a.at))),
        }
    }

    // ---- then share what's left of the day between the others
    // (never more sessions than its normal length takes: a one hour breakfast that runs a bit
    // longer today is still one breakfast)
    let most = |a: &Activity| if a.whole { 1 } else { count(a.minutes(), cfg.block as i64) };
    let pieces = |i: usize, m: i64| split(m, count(m, cfg.block as i64).min(most(acts[i])), step);
    let wish: Vec<(usize, i64)> = (0..acts.len()).filter(|i| acts[*i].when != When::At && want[*i] > 0).map(|i| (i, want[i])).collect();
    let mut order = Rng::new(seed, [4, day_nr, 0]);
    // what comes up on fewer days is the first to go
    let mut by_rank: Vec<(u8, u64, usize)> = wish.iter().enumerate().map(|(k, (i, _))| (acts[*i].often.rank(), if cfg.vary { order.next() } else { k as u64 }, k)).collect();
    by_rank.sort();
    let need: i64 = wish.iter().map(|w| w.1).sum();
    // how much each of them gets out of `cap` minutes
    let share = |cap: i64| -> Vec<i64> {
        if cap >= need {
            return wish.iter().map(|w| w.1).collect();
        }
        // everything keeps at least half an hour if possible
        let mut v = vec![0; wish.len()];
        let mut sum = 0;
        for (_, _, k) in &by_rank {
            let low = least(acts[wish[*k].0]).min(wish[*k].1);
            if sum + low <= cap {
                sum += low;
                v[*k] = low;
            }
        }
        // and the rest goes by how much each wants
        let over: i64 = wish.iter().zip(&v).filter(|(_, v)| **v > 0).map(|(w, v)| w.1 - v).sum();
        let part = if over > 0 { (cap - sum) as f64 / over as f64 } else { 0.0 };
        let mut short: Vec<(f64, usize)> = vec![]; // what rounding down took from each
        let mut left = cap - sum;
        for (k, m) in v.iter_mut().enumerate().filter(|(_, m)| **m > 0) {
            let more = (wish[k].1 - *m) as f64 * part;
            let got = (more / step as f64).floor() as i64 * step;
            short.push((more - got as f64, k));
            *m += got;
            left -= got;
        }
        short.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, k) in short {
            if left >= step && v[k] + step <= wish[k].1 {
                v[k] += step;
                left -= step;
            }
        }
        v
    };
    // as much as fits, with the breaks in between
    let time = free.total();
    let takes = |v: &[i64]| {
        let n: i64 = wish.iter().zip(v).filter(|(_, m)| **m > 0).map(|((i, _), m)| pieces(*i, *m).len() as i64).sum();
        v.iter().sum::<i64>() + (n - free.0.len() as i64).max(0) * brk
    };
    let mut cap = need.min(left);
    let mut give = share(cap);
    while cap > 0 && takes(&give) > time {
        cap -= step;
        give = share(cap.max(0));
    }
    let limit = cap == left;
    if cap < need {
        let mut fits = need;
        while fits > cap && takes(&share(fits)) > time {
            fits -= step;
        }
        out.tight = Some(Tight { day: d.day, asked, fits: cfg.max_day as i64 - left + fits.max(cap), limit });
    }
    let rest: Vec<(usize, i64)> = wish.iter().zip(&give).filter(|(_, m)| **m > 0).map(|(w, m)| (w.0, *m)).collect();

    // ---- split into sessions and mix them
    let mut queues: Vec<(usize, VecDeque<i64>)> = rest.iter().map(|(i, m)| (*i, pieces(*i, *m).into())).collect();
    let mut line: Vec<(usize, i64)> = vec![];
    while queues.iter().any(|q| !q.1.is_empty()) {
        let mut round: Vec<usize> = (0..queues.len()).filter(|k| !queues[*k].1.is_empty()).collect();
        if cfg.vary {
            order.shuffle(&mut round);
        }
        for k in round {
            if let Some(len) = queues[k].1.pop_front() {
                line.push((queues[k].0, len));
            }
        }
    }

    // ---- place them: first those with a part of the day of their own
    for part in [When::Morning, When::Afternoon, When::Evening, When::Any] {
        let win = part.window();
        let mut todo: VecDeque<(usize, i64)> = line.iter().filter(|(i, _)| acts[*i].when == part).copied().collect();
        // when spread out, every session gets its share of the free time and sits in its middle
        let open: Vec<(i64, i64)> = free.0.iter().map(|(a, b)| ((*a).max(win.0), (*b).min(win.1))).filter(|(a, b)| a < b).collect();
        let (all, work) = (open.iter().map(|(a, b)| b - a).sum::<i64>() as f64, todo.iter().map(|t| t.1).sum::<i64>().max(1) as f64);
        let clock = |mut m: i64| {
            for (a, b) in &open {
                if m <= b - a {
                    return a + m;
                }
                m -= b - a;
            }
            open.last().map_or(0, |o| o.1)
        };
        let mut before = 0;
        while let Some((i, len)) = todo.pop_front() {
            let a = acts[i];
            let middle = clock(((before as f64 + len as f64 / 2.0) * all / work) as i64);
            let mut l = len;
            let spot = loop {
                // packed: as early as possible
                let target = if cfg.spread { middle - l / 2 } else { 0 };
                if let Some(s) = free.near(target, l, win, step).or_else(|| free.near(target, l, win, STEP)) {
                    break Some(s);
                }
                // a bit shorter, if it doesn't fit anywhere
                if l - step < least(a) {
                    break None;
                }
                l -= step;
            };
            before += len;
            match spot {
                Some(s) => {
                    free.cut(s - brk, s + l + brk);
                    placed.push((a, s, l));
                    if most(a) > 1 && len - l >= least(a) {
                        todo.push_back((i, len - l));
                    }
                }
                None => out.why.push((a.id, Why::Full(part))),
            }
        }
    }

    // ---- if there's still time, those that came up short get some of it
    left -= placed.iter().filter(|p| p.0.when != When::At).map(|p| p.2).sum::<i64>();
    let mut again = true;
    while std::mem::take(&mut again) {
        for (_, _, k) in &by_rank {
            let (a, want) = (acts[wish[*k].0], wish[*k].1);
            let mine = || placed.iter().filter(|p| p.0.id == a.id).map(|p| p.2);
            let (n, missing) = (mine().count() as i64, want - mine().sum::<i64>());
            let mut l = missing.min(left).min(if most(a) > 1 { (cfg.block as i64).max(least(a)) } else { missing });
            if n >= most(a) || missing < least(a).min(want) {
                continue;
            }
            while l >= least(a).min(want) {
                if let Some(s) = free.near(0, l, a.when.window(), step).or_else(|| free.near(0, l, a.when.window(), STEP)) {
                    free.cut(s - brk, s + l + brk);
                    placed.push((a, s, l));
                    left -= l;
                    again = true;
                    break;
                }
                l -= STEP;
            }
        }
    }
    // (and for the ones that got nothing at all, why)
    for (i, _) in &wish {
        let a = acts[*i];
        if !placed.iter().any(|p| p.0.id == a.id) && !out.why.iter().any(|w| w.0 == a.id) {
            out.why.push((a.id, if limit { Why::Limit } else { Why::Full(a.when) }));
        }
    }

    // ---- name them
    placed.sort_by_key(|p| p.1);
    let mut joined: Vec<(&Activity, i64, i64)> = vec![];
    for p in placed {
        // join back-to-back sessions of the same activity (no breaks)
        match joined.last_mut() {
            Some(m) if m.0.id == p.0.id && m.1 + m.2 == p.1 && p.0.choices().is_empty() => m.2 += p.2,
            _ => joined.push(p),
        }
    }
    let mut names = Rng::new(seed, [5, day_nr, 0]);
    for (a, s, len) in joined {
        let title = used.pick(a, cfg.vary, &mut names);
        out.sessions.push(Session { act: a.id, title, color: a.color.clone(), start: midnight + Duration::minutes(s), end: midnight + Duration::minutes(s + len), keep: false });
    }
    out
}

/// After session `moved` got a new time: whatever it landed on goes to the nearest free time of
/// that day, everything else stays. Returns the titles of sessions there's no more room for.
pub fn make_way(inp: &Input, days: &[DayPlan], sessions: &mut Vec<Session>, moved: usize) -> Vec<String> {
    let m = sessions[moved].clone();
    let mut i = 0;
    let hit = take(sessions, |s| {
        i += 1;
        i - 1 != moved && s.start < m.end && s.end > m.start
    });
    find_room(inp, days, sessions, hit)
}

/// After the calendar changed: sessions that are over an event now go to the nearest free time
/// (but not the kept ones), everything else stays. Returns what there's no more room for.
pub fn make_fit(inp: &Input, days: &[DayPlan], sessions: &mut Vec<Session>) -> Vec<String> {
    let hit = take(sessions, |s| !s.keep && inp.busy.iter().any(|(a, b)| s.start < *b && s.end > *a));
    find_room(inp, days, sessions, hit)
}

/// Takes out the sessions `f` picks.
fn take(sessions: &mut Vec<Session>, mut f: impl FnMut(&Session) -> bool) -> Vec<Session> {
    let mut out = vec![];
    sessions.retain(|s| {
        let hit = f(s);
        if hit {
            out.push(s.clone());
        }
        !hit
    });
    out
}

/// Puts `hit` back in, each as close as possible to where it was.
fn find_room(inp: &Input, days: &[DayPlan], sessions: &mut Vec<Session>, hit: Vec<Session>) -> Vec<String> {
    let mut lost = vec![];
    for mut h in hit {
        let Some(d) = days.iter().find(|d| h.start >= d.start && h.start < d.end) else { continue };
        let midnight = d.day.and_hms_opt(0, 0, 0).unwrap_or_default();
        let min = |t: NaiveDateTime| (t - midnight).num_seconds().div_euclid(60);
        let brk = inp.cfg.brk as i64;
        let mut free = Free(vec![(min(d.start), min(d.end))]);
        free.cut(i64::MIN / 2, min(inp.now) + 1);
        for (s, e) in inp.busy {
            free.cut(min(*s) - brk, min(*e) + brk);
        }
        for s in sessions.iter() {
            free.cut(min(s.start) - brk, min(s.end) + brk);
        }
        let (len, at, grid) = (h.minutes(), min(h.start), inp.cfg.grid());
        let spot = [len, len * 3 / 4 / STEP * STEP, len / 2 / STEP * STEP]
            .into_iter()
            .filter(|l| *l >= len.min(LEAST))
            .find_map(|l| free.near(at, l, (0, 2880), grid).or_else(|| free.near(at, l, (0, 2880), STEP)).map(|s| (s, l)));
        match spot {
            Some((s, l)) => {
                h.start = midnight + Duration::minutes(s);
                h.end = h.start + Duration::minutes(l);
                sessions.push(h);
            }
            None => lost.push(h.title),
        }
    }
    sessions.sort_by_key(|s| (s.start, s.end));
    lost
}

/// The user's kind of plan: many activities, a full day.
#[cfg(test)]
pub fn sample_acts() -> Vec<Activity> {
    let mut v = vec![
        Activity::new("Study", 6.0, Often::Daily, When::Any, "9"),
        Activity::new("Exercise", 1.0, Often::Daily, When::Any, "2"),
        Activity::new("Draw", 4.0, Often::Some, When::Any, "6"),
        Activity::new("Gaming", 1.5, Often::Most, When::Any, "3"),
        Activity::new("Breakfast", 1.0, Often::Daily, When::Morning, "1"),
        Activity::new("Lunch", 1.0, Often::Daily, When::Afternoon, "4"),
        Activity::new("Dinner", 1.0, Often::Daily, When::Evening, "5"),
    ];
    v[3].options = "Arcade, Puzzle, Racing, Story".into();
    v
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
    type Times = Vec<(NaiveDateTime, NaiveDateTime)>;

    /// A plan from Dec 8 (a Tuesday), 2026.
    fn make(cfg: &PlanSettings, busy: &[(NaiveDateTime, NaiveDateTime)], now: NaiveDateTime, seed: u64) -> Plan {
        plan(&Input { cfg, from: d(8), now, busy, done: &[], keep: &[], seed, seeds: &HashMap::new(), most: &HashMap::new() })
    }
    fn cfg(acts: Vec<Activity>) -> PlanSettings {
        let mut c = PlanSettings { acts, ..Default::default() };
        c.number();
        c
    }
    fn mins(p: &Plan, act: u32) -> i64 {
        p.sessions.iter().filter(|x| x.act == act).map(|x| x.minutes()).sum()
    }
    /// "Study 09:00-10:00"
    fn show(s: &[Session]) -> Vec<String> {
        s.iter().map(|s| format!("{} {}-{}", s.title, s.start.format("%H:%M"), s.end.format("%H:%M"))).collect()
    }
    /// What must hold for every plan.
    fn check(p: &Plan, cfg: &PlanSettings, busy: &[(NaiveDateTime, NaiveDateTime)], now: NaiveDateTime) {
        let brk = Duration::minutes(cfg.brk as i64);
        for w in p.sessions.windows(2) {
            assert!(w[0].end <= w[1].start, "overlap: {w:?}");
        }
        for x in &p.sessions {
            assert!(x.start >= now, "in the past: {x:?}");
            assert!(x.minutes() >= STEP && x.minutes() % STEP == 0, "{x:?}");
            assert!(busy.iter().all(|(a, b)| x.end + brk <= *a || x.start >= *b + brk), "over an event: {x:?}");
            assert!(p.days.iter().any(|d| x.start >= d.start && x.end <= d.end && !d.off), "outside the days: {x:?}");
        }
        for d in &p.days {
            let day: Vec<&Session> = p.sessions.iter().filter(|s| s.start >= d.start && s.start < d.end).collect();
            assert!(day.windows(2).all(|w| w[0].end + brk <= w[1].start), "no break: {day:?}");
            let sum: i64 = day.iter().map(|s| s.minutes()).sum();
            assert!(sum <= cfg.max_day as i64, "{sum} minutes on {}", d.day);
        }
    }

    #[test]
    fn plans_fit_and_differ() {
        let busy = [(t(8, 13, 0), t(8, 14, 0)), (t(9, 18, 30), t(9, 20, 0))];
        let now = t(8, 10, 7);
        let mut cfg = PlanSettings { days: 7, ..Default::default() };
        cfg.acts[3].options = "Racing, Puzzle, Shooter".into();
        let p = make(&cfg, &busy, now, 42);
        // same seed, same plan; another seed, another plan
        assert_eq!(p, make(&cfg, &busy, now, 42));
        assert_ne!(p.sessions, make(&cfg, &busy, now, 43).sessions);
        check(&p, &cfg, &busy, now);
        // "every day" ones come up every day; the others don't
        for di in 0..7 {
            assert!(p.sessions.iter().any(|x| x.act == 1 && x.start.date() == d(8 + di)), "no Study on day {di}");
        }
        let draw_days = (0..7).filter(|di| p.sessions.iter().any(|x| x.act == 3 && x.start.date() == d(8 + di))).count();
        assert!(draw_days > 0 && draw_days < 7, "Draw on {draw_days} days");
        // games: every option shows up, titles come from the list
        let games: Vec<&str> = p.sessions.iter().filter(|x| x.act == 4).map(|x| x.title.as_str()).collect();
        for g in ["Racing", "Puzzle", "Shooter"] {
            assert!(games.contains(&g), "{g} never planned: {games:?}");
        }
        assert!(games.iter().all(|g| ["Racing", "Puzzle", "Shooter"].contains(g)));
        assert!(games.windows(2).all(|w| w[0] != w[1]), "twice in a row: {games:?}");
    }

    #[test]
    fn exact_when_not_varied() {
        let mut c = cfg(vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("Read", 1.0, Often::Daily, When::Any, "5")]);
        (c.days, c.vary) = (2, false);
        let p = make(&c, &[], t(1, 0, 0), 1);
        assert_eq!((mins(&p, 1), mins(&p, 2)), (240, 120));
        assert!(p.why.is_empty() && p.tight.is_empty());
        assert_eq!(show(&p.sessions[..3]), ["Study 09:00-10:00", "Read 10:15-11:15", "Study 11:30-12:30"], "in the order of the list");
    }

    /// Before 0.2.7 anything that shrank below half an hour vanished without a word: with seven
    /// activities and a limit of 6 hours, half of the "every day" ones were missing.
    #[test]
    fn nothing_vanishes_from_a_full_day() {
        let mut c = cfg(sample_acts());
        (c.day_start, c.day_end, c.max_day) = (330, 1260, 360);
        for seed in 0..300 {
            let p = make(&c, &[], t(8, 0, 0), seed);
            check(&p, &c, &[], t(8, 0, 0));
            for a in c.acts.iter().filter(|a| a.often == Often::Daily) {
                assert!(mins(&p, a.id) >= 30, "seed {seed}: no {}", a.name);
            }
            // what asked for the most gets the most
            assert!(mins(&p, 1) >= mins(&p, 2), "seed {seed}");
            let total: i64 = p.sessions.iter().map(|s| s.minutes()).sum();
            assert!(total >= 285, "seed {seed}: only {total} minutes");
            // and it says that the limit did it
            assert!(p.tight.len() == 1 && p.tight[0].limit && p.tight[0].asked > 360);
        }
        // room for everything and no limit in the way: everything at its length
        (c.max_day, c.vary) = (24 * 60, false);
        c.acts[0].hours = 3.0;
        c.acts[2].off = true;
        c.acts[3].often = Often::Daily;
        let p = make(&c, &[], t(8, 0, 0), 5);
        assert_eq!(c.acts.iter().map(|a| mins(&p, a.id)).collect::<Vec<_>>(), [180, 60, 0, 90, 60, 60, 60]);
        assert!(p.tight.is_empty() && p.why.is_empty(), "{:?}", p.why);
    }

    #[test]
    fn parts_of_the_day_are_kept() {
        let mut c = cfg(sample_acts());
        c.day_start = 330;
        for seed in 0..200 {
            c.spread = seed % 2 == 0;
            let busy = [(t(8, 9, 0), t(8, 11, 0)), (t(8, 17, 0), t(8, 18, 0))];
            let p = make(&c, &busy, t(8, 0, 0), seed);
            check(&p, &c, &busy, t(8, 0, 0));
            for s in &p.sessions {
                let m = (s.start - t(8, 0, 0)).num_minutes();
                let (lo, hi) = c.act(s.act).unwrap().when.window();
                assert!(m >= lo && m < hi, "{s:?}");
            }
        }
        // late in the morning there's no more breakfast today, and it says why
        let busy = [(t(8, 11, 0), t(8, 13, 0))];
        let p = make(&c, &busy, t(8, 10, 40), 3);
        assert_eq!((mins(&p, 5), p.why.get(&5)), (0, Some(&Why::Full(When::Morning))));
        let p = make(&c, &[], t(8, 12, 30), 3);
        assert_eq!((mins(&p, 5), p.why.get(&5)), (0, Some(&Why::Over(When::Morning))));
        assert!(mins(&p, 6) > 0 && mins(&p, 7) > 0);
    }

    #[test]
    fn set_times() {
        let mut c = cfg(vec![Activity::new("Study", 5.0, Often::Daily, When::Any, "9"), Activity { at: 13 * 60, ..Activity::new("Lunch", 1.0, Often::Daily, When::At, "4") }]);
        let lunch = |c: &PlanSettings, busy: &[(NaiveDateTime, NaiveDateTime)], now, seed| {
            let p = make(c, busy, now, seed);
            check(&p, c, busy, now);
            let l: Vec<Session> = p.sessions.iter().filter(|s| s.act == 2).cloned().collect();
            (show(&l).join(" "), p.why.get(&2).copied())
        };
        for seed in 0..50 {
            assert_eq!(lunch(&c, &[], t(8, 0, 0), seed).0, "Lunch 13:00-14:00", "always on time and at its full length");
        }
        // taken: as close as possible (with a break in between)
        assert_eq!(lunch(&c, &[(t(8, 12, 30), t(8, 13, 30))], t(8, 0, 0), 1).0, "Lunch 13:45-14:45");
        assert_eq!(lunch(&c, &[(t(8, 12, 50), t(8, 15, 0))], t(8, 0, 0), 1).0, "Lunch 11:35-12:35");
        // only a short gap: a shorter lunch
        assert_eq!(lunch(&c, &[(t(8, 9, 0), t(8, 12, 45)), (t(8, 14, 0), t(8, 19, 0))], t(8, 0, 0), 1).0, "Lunch 13:00-13:45");
        // nothing free near it, or too late
        assert_eq!(lunch(&c, &[(t(8, 9, 0), t(8, 19, 0))], t(8, 0, 0), 1), ("".into(), Some(Why::TimeTaken(780))));
        assert_eq!(lunch(&c, &[], t(8, 13, 20), 1).0, "Lunch 13:20-14:20");
        assert_eq!(lunch(&c, &[], t(8, 16, 0), 1), ("".into(), Some(Why::Over(When::At))));
        // a time after midnight in a day that runs past it
        (c.day_start, c.day_end, c.acts[1].at) = (18 * 60, 3 * 60, 30);
        let p = make(&c, &[], t(8, 0, 0), 1);
        assert_eq!(p.sessions.iter().find(|s| s.act == 2).map(|s| s.start), Some(t(9, 0, 30)));
    }

    #[test]
    fn weekdays_and_switched_off() {
        let mut c = cfg(vec![
            Activity { weekdays: 0b0010100, ..Activity::new("Gym", 1.0, Often::Days, When::Any, "2") }, // Tue, Thu
            Activity::new("Read", 1.0, Often::Daily, When::Any, "5"),
            Activity { off: true, ..Activity::new("Draw", 1.0, Often::Daily, When::Any, "6") },
        ]);
        c.days = 14; // from Tuesday the 8th
        c.weekdays = ALL_WEEK & !(1 << 6); // no Saturdays
        let p = make(&c, &[], t(1, 0, 0), 7);
        check(&p, &c, &[], t(1, 0, 0));
        let on = |act| p.sessions.iter().filter(|s| s.act == act).map(|s| s.start.date().day()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        assert_eq!(on(1), [8, 10, 15, 17]);
        assert_eq!(on(2), [8, 9, 10, 11, 13, 14, 15, 16, 17, 18, 20, 21]);
        assert_eq!(on(3), [0u32; 0]);
        assert!(!p.why.contains_key(&3), "switched off isn't a problem to report");
        // a single day is planned whatever weekday it is
        (c.days, c.weekdays) = (1, 1);
        assert!(mins(&make(&c, &[], t(1, 0, 0), 7), 2) > 0);
    }

    #[test]
    fn sessions_are_split_sensibly() {
        let split = |total, block, step| split(total, count(total, block), step);
        assert_eq!(split(120, 60, 15), [60, 60]);
        assert_eq!(split(90, 60, 15), [45, 45]);
        assert_eq!(split(75, 60, 15), [75]);
        assert_eq!(split(150, 60, 15), [60, 45, 45]);
        assert_eq!(split(30, 60, 15), [30]);
        assert_eq!(split(120, 25, 5), [25, 25, 25, 25, 20]);
        assert_eq!(split(40, 15, 15), [15, 15, 10]);
        assert_eq!(split(20, 60, 15), [20]);
        for total in (5..600).step_by(5) {
            for block in [15, 25, 50, 60, 90, 240] {
                for step in [5, 15] {
                    let s = split(total, block, step);
                    assert_eq!(s.iter().sum::<i64>(), total, "{total} {block} {step}");
                    assert!(s.iter().all(|x| *x >= 5), "{total} {block} {step}: {s:?}");
                }
            }
        }
        // an hour of something is one session, whatever length it gets that day
        let mut c = cfg(sample_acts());
        (c.day_start, c.max_day) = (330, 24 * 60);
        for seed in 0..300 {
            c.spread = seed % 2 == 0;
            let busy = [(t(8, 7, 0), t(8, 9, 0)), (t(8, 13, 0), t(8, 16, 15))];
            let p = make(&c, &busy, t(8, 0, 0), seed);
            for a in [2, 5, 6, 7] {
                let s: Vec<i64> = p.sessions.iter().filter(|s| s.act == a).map(|s| s.minutes()).collect();
                assert!(s.len() == 1 && (30..=75).contains(&s[0]), "seed {seed}: {} {s:?}", c.act(a).unwrap().name);
            }
        }
        // "in one go"
        let mut c = cfg(vec![Activity { whole: true, ..Activity::new("Film", 3.0, Often::Daily, When::Any, "2") }]);
        c.vary = false;
        assert_eq!(show(&make(&c, &[], t(8, 0, 0), 1).sessions), ["Film 09:00-12:00"]);
        // 25 minutes with 5 minute breaks
        (c.acts[0].whole, c.acts[0].hours, c.block, c.brk) = (false, 1.25, 25, 5);
        assert_eq!(show(&make(&c, &[], t(8, 0, 0), 1).sessions), ["Film 09:00-09:25", "Film 09:30-09:55", "Film 10:00-10:25"]);
        // no breaks: one after the other is one long session
        (c.acts[0].hours, c.block, c.brk) = (2.0, 60, 0);
        assert_eq!(show(&make(&c, &[], t(8, 0, 0), 1).sessions), ["Film 09:00-11:00"]);
    }

    #[test]
    fn kept_sessions_stay() {
        let mut c = cfg(sample_acts());
        (c.days, c.max_day) = (3, 600);
        let none = HashMap::new();
        let mut keep = make(&c, &[], t(8, 0, 0), 1).sessions;
        let k = keep.iter().position(|s| s.act == 1).unwrap();
        keep[k].keep = true;
        let kept = keep[k].clone();
        for seed in 0..100 {
            let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &keep, seed, seeds: &none, most: &HashMap::new() });
            check(&q, &c, &[], t(8, 0, 0));
            assert!(q.sessions.contains(&kept), "seed {seed}");
            assert_eq!(q.sessions.iter().filter(|s| s.keep).count(), 1);
        }
        // it counts: 3 hours a day are 3 hours, kept or not
        (c.vary, c.acts[0].hours, c.max_day) = (false, 3.0, 24 * 60);
        let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &keep, seed: 1, seeds: &none, most: &HashMap::new() });
        assert_eq!(mins(&q, 1), 3 * 180);
        // gone when its activity is
        c.acts.remove(0);
        let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &keep, seed: 1, seeds: &none, most: &HashMap::new() });
        assert!(!q.sessions.iter().any(|s| s.act == 1));
    }

    /// What was taken out doesn't come back when the plan is made again.
    #[test]
    fn removed_sessions_stay_away() {
        let mut c = cfg(sample_acts());
        (c.days, c.max_day) = (2, 360);
        // Study was cut down to two hours on the 8th, Lunch is gone from the 9th
        let most = HashMap::from([((1, d(8)), 120), ((6, d(9)), 0)]);
        for seed in 0..100 {
            let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &[], seed, seeds: &HashMap::new(), most: &most });
            check(&q, &c, &[], t(8, 0, 0));
            let on = |act, day| q.sessions.iter().filter(|s| s.act == act && s.start.date() == d(day)).map(|s| s.minutes()).sum::<i64>();
            assert!((30..=120).contains(&on(1, 8)) && on(1, 9) >= 30, "seed {seed}");
            assert!(on(6, 8) >= 30 && on(6, 9) == 0, "seed {seed}");
        }
        // and the reason is given when that leaves none of it
        c.days = 1;
        let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &[], seed: 1, seeds: &HashMap::new(), most: &HashMap::from([((6, d(8)), 0)]) });
        assert_eq!((mins(&q, 6), q.why.get(&6)), (0, Some(&Why::Removed)));
    }

    /// Planning the rest of a day counts what an earlier plan already put in it.
    #[test]
    fn what_is_done_counts() {
        let mut c = cfg(vec![Activity::new("Study", 4.0, Often::Daily, When::Any, "9"), Activity { options: "Chess, Go".into(), ..Activity::new("Games", 1.0, Often::Daily, When::Any, "3") }]);
        c.vary = false;
        let done = [("Study".to_string(), t(8, 9, 0), t(8, 12, 0)), ("go".to_string(), t(8, 12, 15), t(8, 13, 15))];
        let busy: Times = done.iter().map(|x| (x.1, x.2)).collect();
        let p = plan(&Input { cfg: &c, from: d(8), now: t(8, 13, 0), busy: &busy, done: &done, keep: &[], seed: 1, seeds: &HashMap::new(), most: &HashMap::new() });
        assert_eq!(show(&p.sessions), ["Study 13:30-14:30"]);
    }

    #[test]
    fn changing_one_thing_leaves_the_rest_alone() {
        let mut c = PlanSettings { days: 7, ..Default::default() };
        let days = |p: &Plan, act| p.sessions.iter().filter(|s| s.act == act).map(|s| s.start.date()).collect::<HashSet<_>>();
        let p = make(&c, &[], t(8, 0, 0), 11);
        c.acts[0].hours = 3.0;
        let q = make(&c, &[], t(8, 0, 0), 11);
        for act in 2..=4 {
            assert_eq!(days(&p, act), days(&q, act));
            assert_eq!(mins(&p, act), mins(&q, act));
        }
        // shuffling one day changes that day only
        c.acts[3].options = "A, B, C".into();
        let p = make(&c, &[], t(8, 0, 0), 11);
        let on = |p: &Plan, that: bool| p.sessions.iter().filter(|s| (s.start.date() == d(10)) == that).map(|s| (s.act, s.start, s.end)).collect::<Vec<_>>();
        let mut other = 0;
        for s in 0..20 {
            let q = plan(&Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &[], done: &[], keep: &[], seed: 11, seeds: &HashMap::from([(d(10), s)]), most: &HashMap::new() });
            assert_eq!(on(&p, false), on(&q, false));
            other += (on(&p, true) != on(&q, true)) as i32;
        }
        assert!(other > 10, "only {other} of 20 were different");
    }

    #[test]
    fn spread_out_uses_the_whole_day() {
        let mut c = cfg(vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("Read", 2.0, Often::Daily, When::Any, "5")]);
        (c.vary, c.spread) = (false, true); // 09:00 to 23:00, four hours in it
        let p = make(&c, &[], t(8, 0, 0), 1);
        check(&p, &c, &[], t(8, 0, 0));
        let gaps: Vec<i64> = p.sessions.windows(2).map(|w| (w[1].start - w[0].end).num_minutes()).collect();
        assert!(p.sessions.len() == 4 && gaps.iter().all(|g| (120..=180).contains(g)), "{gaps:?}");
        c.spread = false;
        let p = make(&c, &[], t(8, 0, 0), 1);
        assert_eq!(p.sessions.last().map(|s| s.end), Some(t(8, 13, 45)), "packed: done by early afternoon");
    }

    #[test]
    fn moving_one_makes_the_others_give_way() {
        let mut c = cfg(vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("Read", 1.0, Often::Daily, When::Any, "5")]);
        c.vary = false;
        let busy = [(t(8, 12, 45), t(8, 13, 45))];
        let none = HashMap::new();
        let inp = Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &busy, done: &[], keep: &[], seed: 1, seeds: &none, most: &HashMap::new() };
        let p = plan(&inp);
        assert_eq!(show(&p.sessions), ["Study 09:00-10:00", "Read 10:15-11:15", "Study 11:30-12:30"]);
        // Read is in the way and goes to the closest free hour; the second Study stays
        let mut s = p.sessions.clone();
        (s[0].start, s[0].end, s[0].keep) = (t(8, 10, 30), t(8, 11, 15), true);
        assert!(make_way(&inp, &p.days, &mut s, 0).is_empty());
        assert_eq!(show(&s), ["Read 09:15-10:15", "Study 10:30-11:15", "Study 11:30-12:30"]);
        // no room left at all: says so
        let busy = [(t(8, 9, 0), t(8, 10, 0)), (t(8, 11, 30), t(8, 23, 0))];
        let inp = Input { busy: &busy, ..inp };
        let mut s = p.sessions[..2].to_vec();
        (s[0].start, s[0].end) = (t(8, 10, 15), t(8, 11, 15));
        assert_eq!(make_way(&inp, &p.days, &mut s, 0), ["Read"]);
        assert_eq!(s.len(), 1);
    }

    /// Lots of random setups: whatever is asked, the plan keeps its promises.
    #[test]
    fn random_setups() {
        for seed in 0..3000u64 {
            let mut r = Rng::new(seed, [9, 9, 9]);
            let n = r.below(9);
            let mut c = cfg((0..n)
                .map(|i| Activity {
                    whole: r.below(5) == 0,
                    off: r.below(8) == 0,
                    at: r.below(288) as u32 * 5,
                    weekdays: r.below(128) as u8,
                    options: if r.below(3) == 0 { "A, B, C".into() } else { String::new() },
                    ..Activity::new(&format!("Act {i}"), r.below(40) as f64 * 0.25, Often::ALL[r.below(5)].0, When::ALL[r.below(5)].0, "7")
                })
                .collect());
            c.days = 1 + r.below(10) as u32;
            c.weekdays = 1 + r.below(127) as u8;
            (c.day_start, c.day_end) = (r.below(96) as u32 * 15, r.below(96) as u32 * 15);
            c.max_day = r.below(100) as u32 * 15;
            c.block = 15 + r.below(46) as u32 * 5;
            c.brk = r.below(13) as u32 * 5;
            (c.spread, c.vary) = (r.below(2) == 0, r.below(3) > 0);
            let busy: Times = (0..r.below(12))
                .map(|i| {
                    let s = t(8, 0, 0) + Duration::minutes(i as i64 * 1200 + r.below(700) as i64);
                    (s, s + Duration::minutes(5 + r.below(300) as i64))
                })
                .collect();
            let now = t(8, 0, 0) + Duration::minutes(r.below(2000) as i64);
            let p = make(&c, &busy, now, seed);
            check(&p, &c, &busy, now);
            for a in &c.acts {
                assert!(a.ready() || mins(&p, a.id) == 0);
                assert!(!a.ready() || mins(&p, a.id) > 0 || p.why.contains_key(&a.id), "seed {seed}: {} is missing without a reason", a.name);
            }
            // move something somewhere: still no overlaps, and nothing else changes length for free
            if !p.sessions.is_empty() {
                let mut s = p.sessions.clone();
                let k = r.below(s.len());
                let len = s[k].end - s[k].start;
                s[k].start += Duration::minutes(r.below(60) as i64 * 5 - 150);
                s[k].end = s[k].start + len;
                let none = HashMap::new();
                let inp = Input { cfg: &c, from: d(8), now, busy: &busy, done: &[], keep: &[], seed, seeds: &none, most: &HashMap::new() };
                let lost = make_way(&inp, &p.days, &mut s, k);
                assert_eq!(s.len() + lost.len(), p.sessions.len());
                assert!(s.windows(2).all(|w| w[0].end <= w[1].start), "seed {seed}: {s:?}");
            }
        }
    }

    /// More than fits: the day gets as full as it may be, not an hour less from rounding.
    #[test]
    fn a_full_day_uses_the_limit() {
        for limit in [180, 360, 540] {
            let c = PlanSettings { max_day: limit, day_start: 330, day_end: 1260, ..cfg(sample_acts()) };
            for seed in 0..200 {
                let p = make(&c, &[], t(8, 0, 0), seed);
                let sum: i64 = p.sessions.iter().map(|x| x.minutes()).sum();
                let asked = p.tight.first().map_or(sum, |t| t.asked);
                assert!(sum <= limit as i64 && sum >= (limit as i64 - 15).min(asked), "seed {seed}: {sum} of {limit}");
            }
        }
    }

    /// Only a few free hours left: they get used, and what's left out has a reason.
    #[test]
    fn little_free_time_is_used_well() {
        let c = PlanSettings { max_day: 600, day_start: 330, day_end: 1260, ..cfg(sample_acts()) };
        let busy = [(t(8, 11, 0), t(8, 12, 0)), (t(8, 14, 0), t(8, 16, 0))];
        for seed in 0..300 {
            let p = make(&c, &busy, t(8, 12, 0), seed);
            check(&p, &c, &busy, t(8, 12, 0));
            // 12:15-13:45 and 16:15-21:00 are free: 6h 15m, some of it for breaks
            let sum: i64 = p.sessions.iter().map(|x| x.minutes()).sum();
            assert!(sum >= 255, "seed {seed}: only {sum} minutes: {:?}", show(&p.sessions));
            assert_eq!(p.why.get(&5), Some(&Why::Over(When::Morning)), "breakfast is over");
        }
    }

    #[test]
    fn new_events_push_sessions_away() {
        let c = PlanSettings { vary: false, ..cfg(vec![Activity::new("A", 1.0, Often::Daily, When::Any, "1"), Activity::new("B", 1.0, Often::Daily, When::Any, "2"), Activity::new("C", 1.0, Often::Daily, When::Any, "3")]) };
        let p = make(&c, &[], t(8, 0, 0), 1);
        assert_eq!(show(&p.sessions), ["A 09:00-10:00", "B 10:15-11:15", "C 11:30-12:30"]);
        let (none, most) = (HashMap::new(), HashMap::new());
        let busy = [(t(8, 10, 30), t(8, 11, 45))];
        let inp = Input { cfg: &c, from: d(8), now: t(8, 0, 0), busy: &busy, done: &[], keep: &[], seed: 1, seeds: &none, most: &most };
        // a kept one stays where it was put, the other makes room and goes to the nearest gap
        let mut s = p.sessions.clone();
        s[2].keep = true;
        assert!(make_fit(&inp, &p.days, &mut s).is_empty());
        assert_eq!(show(&s), ["A 09:00-10:00", "C 11:30-12:30", "B 12:45-13:45"]);
        // nothing is in the way: nothing changes
        let before = s.clone();
        assert!(make_fit(&inp, &p.days, &mut s).is_empty());
        assert_eq!(s, before);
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

    /// Settings saved by 0.2.6 load with everything in them, and the new ones survive saving.
    #[test]
    fn saved_settings_load() {
        let json = r#"{"days":1,"day_start":330,"day_end":1260,"max_day":360,"block":60,"brk":15,"spread":false,"avoid":true,"replace":true,"calendar":null,"remind":"start","vary":true,
            "acts":[{"name":"Study","hours":6.0,"often":"daily","when":"any","color":"9","options":""},{"name":"ארוחת ערב","hours":1.0,"often":"most","when":"evening","color":"5","options":"A, B"}]}"#;
        let mut s: PlanSettings = serde_json::from_str(json).unwrap();
        s.upgrade();
        assert_eq!((s.day_start, s.day_end, s.max_day, s.weekdays), (330, 1260, 360, ALL_WEEK));
        assert_eq!((s.acts[0].hours, s.acts[0].weekdays, s.acts[0].off, s.acts[0].whole), (6.0, ALL_WEEK, false, false));
        assert_eq!((s.acts[1].often, s.acts[1].when, s.acts[1].choices().len()), (Often::Most, When::Evening, 2));
        assert!(s.acts[0].id != s.acts[1].id && s.acts.iter().all(|a| a.id > 0));
        (s.acts[0].when, s.acts[0].at, s.acts[0].often, s.acts[0].weekdays, s.acts[0].whole, s.acts[1].off, s.weekdays) = (When::At, 485, Often::Days, 5, true, true, 62);
        s.notify = Notify { default: true, end: true, more: vec![crate::model::Reminder { method: "popup".into(), minutes: 60 }], ..Default::default() };
        let mut again: PlanSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        again.upgrade();
        assert_eq!(s, again);
    }

    /// Up to 0.2.7 it was one of three kinds of notifications.
    #[test]
    fn old_notifications_convert() {
        let load = |json: &str| {
            let mut s: PlanSettings = serde_json::from_str(json).unwrap();
            s.upgrade();
            assert!(!serde_json::to_string(&s).unwrap().contains("\"remind\""));
            s.notify
        };
        let start = Notify { start: true, ..Default::default() };
        assert_eq!(load(r#"{"remind":"start"}"#), start);
        assert_eq!(load(r#"{"remind":"default"}"#), Notify { default: true, ..Default::default() });
        assert_eq!(load(r#"{"remind":"none"}"#), Notify::default());
        // the first time
        assert_eq!(load("{}"), start);
    }
}
