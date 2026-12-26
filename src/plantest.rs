//! Tests of the "Plan my days" window: runs the whole app without a window (see `uitest.rs`) and
//! uses every control.

use crate::app::{Modal, Msg};
use crate::backend::{App as _, Closed};
use crate::model::*;
use crate::planner::{Activity, Often, PlanSettings, When, sample_acts};
use crate::planui::{PlanUi, midnight};
use crate::remind::Notify;
use crate::theme::icon;
use crate::uitest::Rig;
use chrono::{Datelike, Duration, NaiveDate};
use egui::{CursorIcon, Key, Pos2, Rect, pos2, vec2};
use std::time::{Duration as StdDuration, Instant};

const CAL: &str = "me@example.com";

fn today() -> NaiveDate {
    right_now().date_naive()
}

/// Opens the planner at `hour` o'clock today, with these settings.
fn open(r: &mut Rig, hour: u32, cfg: PlanSettings) {
    NOW.set(today().and_hms_opt(hour, 0, 0));
    r.app.planner = Some(PlanUi::new(cfg, today()));
    r.app.planner.as_mut().unwrap().cfg.number();
    r.app.open_planner();
    r.settle();
}

/// Study 2h, Exercise 1h, Read 30m.
fn acts() -> Vec<Activity> {
    vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("Exercise", 1.0, Often::Daily, When::Any, "2"), Activity::new("Read", 0.5, Often::Daily, When::Any, "5")]
}

/// 08:00 to 20:00, always the same lengths and order. (Without the hint under the days, which
/// goes away after the first change and makes room for them.)
fn simple(days: u32, acts: Vec<Activity>) -> PlanSettings {
    PlanSettings { days, day_start: 480, day_end: 1200, max_day: 600, vary: false, hint_done: true, acts, ..Default::default() }
}

/// The planner over an empty calendar, at 7 in the morning.
fn clean(days: u32, acts: Vec<Activity>) -> Rig {
    let mut r = Rig::new(1250.0, 900.0, true);
    r.app.toast = None;
    r.app.buckets.clear();
    open(&mut r, 7, simple(days, acts));
    r
}

/// Puts an event into the calendar, `day` days from now.
fn event(r: &mut Rig, title: &str, day: i64, start: i64, len: i64) {
    let d = today() + Duration::days(day);
    r.app.insert_local(Event { id: title.into(), cal_id: CAL.into(), title: title.into(), start: local_at(d, start), end: local_at(d, start + len), self_organizer: true, ..Default::default() });
}

fn planner(r: &Rig) -> &PlanUi {
    r.app.planner.as_ref().unwrap()
}

/// The plan as (title, days from now, start in minutes, length).
fn plan(r: &Rig) -> Vec<(String, i64, i64, i64)> {
    let of = |s: &crate::planner::Session| {
        let day = (s.start.date() - today()).num_days();
        (s.title.clone(), day, (s.start - midnight(s.start.date())).num_minutes(), s.minutes())
    };
    planner(r).plan.sessions.iter().map(of).collect()
}

/// The same, written down in a test.
fn want(v: &[(&str, i64, i64, i64)]) -> Vec<(String, i64, i64, i64)> {
    v.iter().map(|(t, d, s, l)| (t.to_string(), *d, *s, *l)).collect()
}

/// What `acts()` makes on an empty day.
fn usual(day: i64) -> Vec<(String, i64, i64, i64)> {
    want(&[("Study", day, 480, 60), ("Exercise", day, 555, 60), ("Read", day, 630, 30), ("Study", day, 675, 60)])
}

/// What's in the calendar from this planner: (title, days from now, start, length).
fn planned(r: &Rig) -> Vec<(String, i64, i64, i64)> {
    let mut v: Vec<&Event> = r.app.buckets.values().flatten().filter(|e| e.planned).collect();
    v.sort_by_key(|e| e.start);
    v.dedup_by_key(|e| e.id.clone());
    v.iter().map(|e| (e.title.clone(), (e.start_date() - today()).num_days(), (e.start.naive_local() - midnight(e.start_date())).num_minutes(), (e.end - e.start).num_minutes())).collect()
}

/// Where the days are on screen, by the hours next to them.
struct Grid {
    x: f32,
    col: f32,
    y: f32,
    hour: f32,
}

impl Grid {
    fn of(r: &Rig) -> Grid {
        let hours: Vec<(i64, Rect)> = r.texts().into_iter().filter(|(_, at)| at.left() > 430.0).filter_map(|(t, at)| Some((t.strip_suffix(":00")?.parse().ok()?, at))).collect();
        // (they are the ones that end at the same place)
        let line = |a: &Rect| hours.iter().filter(|h| (h.1.right() - a.right()).abs() < 1.0).count();
        let right = hours.iter().max_by_key(|h| line(&h.1)).unwrap().1.right();
        let mut v: Vec<_> = hours.iter().filter(|h| (h.1.right() - right).abs() < 1.0).collect();
        v.sort_by_key(|h| h.0);
        let (a, b) = (v[0], v[v.len() - 1]);
        let hour = (b.1.center().y - a.1.center().y) / (b.0 - a.0) as f32;
        let x = right + 11.0;
        let end = r.size.x - 28.0 - 22.0;
        let n = planner(r).plan.days.iter().filter(|d| !d.off).count().min(crate::plangrid::columns(end - x + 52.0));
        Grid { x, col: (end - x) / n as f32, y: a.1.center().y - a.0 as f32 * hour, hour }
    }
    /// The middle of day `i` (the first on screen is 0) at minute `m`.
    fn at(&self, i: usize, m: i64) -> Pos2 {
        pos2(self.x + (i as f32 + 0.5) * self.col, self.y + m as f32 / 60.0 * self.hour)
    }
}

/// This text where it's the furthest to the left: in the settings, not in the days.
#[track_caller]
fn left(r: &Rig, text: &str) -> Rect {
    r.all(text).into_iter().min_by(|a, b| a.left().total_cmp(&b.left())).unwrap_or_else(|| r.find(text))
}

#[track_caller]
fn click_left(r: &mut Rig, text: &str) {
    let at = left(r, text).center();
    r.click_at(at);
}

/// Where something is on the line of `label` in the settings: its −, its +, a number…
#[track_caller]
fn on_the_line(r: &Rig, label: &str, text: &str) -> Pos2 {
    let at = left(r, label);
    let hit = r.all(text).into_iter().filter(|x| (x.center().y - at.center().y).abs() < 9.0 && x.left() > at.left()).min_by(|a, b| a.left().total_cmp(&b.left()));
    hit.unwrap_or_else(|| panic!("no {text:?} next to {label:?}")).center()
}

/// Clicks it.
#[track_caller]
fn on_line(r: &mut Rig, label: &str, text: &str) {
    let at = on_the_line(r, label, text);
    r.click_at(at);
}

/// Types into the number on the line of `label`.
#[track_caller]
fn type_on(r: &mut Rig, label: &str, now: &str, text: &str) {
    on_line(r, label, now);
    r.typing(text);
    r.key(Key::Enter);
}

/// Scrolls the settings (the mouse has to be over them).
fn scroll_left(r: &mut Rig, dy: f32) {
    r.move_to(pos2(200.0, 400.0));
    r.wheel(dy);
}

fn menu_open(r: &Rig) -> bool {
    egui::Popup::is_any_open(&r.ctx)
}

fn is_open(r: &Rig) -> bool {
    matches!(r.app.modal, Some(Modal::Planner))
}

#[test]
fn makes_a_plan_when_it_opens() {
    let r = clean(1, acts());
    assert_eq!(plan(&r), usual(0));
    assert!(r.has("3h 30m planned") && r.has("Add 4 events to calendar"));
}

#[test]
fn choosing_the_days() {
    let mut r = clean(1, acts());
    r.click("Tomorrow");
    assert_eq!(plan(&r), usual(1));
    assert!(r.has("Tomorrow, "));
    r.click("Next 7 days");
    assert_eq!(plan(&r), (0..7).flat_map(usual).collect::<Vec<_>>());
    on_line(&mut r, "Days", "−");
    assert_eq!((planner(&r).cfg.days, plan(&r).len()), (6, 24));
    on_line(&mut r, "Days", "+");
    on_line(&mut r, "Days", "+");
    assert_eq!(planner(&r).cfg.days, 8);
    type_on(&mut r, "Days", "8 days", "3");
    assert_eq!((planner(&r).cfg.days, plan(&r).len()), (3, 12));
    // a weekday off (and on again)
    let wd = (today() + Duration::days(1)).weekday().num_days_from_sunday();
    let circles = |r: &Rig| {
        let y = left(r, "Days").center().y + 36.0;
        let mut v: Vec<Rect> = r.texts().into_iter().filter(|(t, at)| t.len() == 1 && "SMTWF".contains(t.as_str()) && (at.center().y - y).abs() < 6.0 && at.left() < 440.0).map(|x| x.1).collect();
        v.sort_by(|a, b| a.left().total_cmp(&b.left()));
        assert_eq!(v.len(), 7);
        v
    };
    let at = circles(&r)[wd as usize].center();
    r.click_at(at);
    assert_eq!(plan(&r), [usual(0), usual(2)].concat());
    r.click_at(at);
    assert_eq!(plan(&r).len(), 12);
    // none of them left: it says so, and one always stays on
    let mut order: Vec<usize> = (0..7).collect();
    order.sort_by_key(|k| (0..3).any(|d| (today() + Duration::days(d)).weekday().num_days_from_sunday() as usize == *k));
    order.rotate_left(1); // (the first one of the others is left for last)
    for k in order {
        let at = circles(&r)[k].center();
        r.click_at(at);
    }
    assert_eq!(planner(&r).cfg.weekdays.count_ones(), 1);
    assert!(plan(&r).is_empty() && r.has("None of these days are planned") && r.has("Nothing to add"));
}

#[test]
fn choosing_a_date() {
    let mut r = clean(1, acts());
    let chip = left(&r, icon::CALENDAR).center();
    r.click_at(chip);
    assert!(menu_open(&r));
    // next month, the 15th
    let next = next_ym(ym_of(today()));
    r.click(icon::RIGHT);
    let d = month_start(next) + Duration::days(14);
    assert!(r.has(&d.format("%B %Y").to_string()));
    let day = r.all("15").into_iter().next_back().unwrap();
    r.click_at(day.center());
    assert!(!menu_open(&r) && is_open(&r));
    assert_eq!(planner(&r).from, d);
    assert_eq!(plan(&r), usual((d - today()).num_days()));
    assert!(r.has(&d.format("%A, %b %-d").to_string()));
    // days that have gone by can't be picked
    if today().day() > 1 {
        r.click("Today");
        r.click_at(chip);
        let first = r.all("1").into_iter().filter(|x| x.left() > chip.x - 10.0 && x.top() > chip.y).min_by(|a, b| a.top().total_cmp(&b.top())).unwrap();
        r.click_at(first.center());
        assert_eq!(planner(&r).from, today());
        r.key(Key::Escape);
        assert!(!menu_open(&r) && is_open(&r));
    }
}

#[test]
fn hours_and_limit() {
    let mut r = clean(1, acts());
    click_left(&mut r, "08:00");
    assert!(menu_open(&r));
    r.click("08:45");
    assert_eq!((planner(&r).cfg.day_start, plan(&r)[0].2), (525, 525));
    // an end after midnight
    click_left(&mut r, "20:00");
    let list = r.find("20:30").center();
    r.move_to(list);
    for _ in 0..20 {
        if !r.has("01:30 next day") {
            r.wheel(-60.0);
        }
    }
    r.click("01:00 next day");
    assert_eq!((planner(&r).cfg.day_end, planner(&r).cfg.end_min()), (60, 1500));
    assert!(r.has("16h 15m"));
    // the limit, by clicking and by typing
    on_line(&mut r, "At most", "−");
    assert_eq!(planner(&r).cfg.max_day, 570);
    type_on(&mut r, "At most", "9h 30m", "2h");
    assert_eq!(planner(&r).cfg.max_day, 120);
    assert!(plan(&r).iter().map(|s| s.3).sum::<i64>() <= 120);
    type_on(&mut r, "At most", "2h", "nonsense");
    assert_eq!(planner(&r).cfg.max_day, 120);
}

/// The activity whose card is open is changed by `f`, and this is what became of it.
fn act(r: &Rig, i: usize) -> Activity {
    planner(r).cfg.acts[i].clone()
}

#[test]
fn changing_an_activity() {
    let mut r = clean(1, acts());
    click_left(&mut r, "Exercise");
    assert!(r.has("How often") && r.has("Time of day"));
    // its name (which the plan follows at once)
    let at = left(&r, "Exercise").center();
    r.click_at(at);
    r.ctrl(Key::A);
    r.typing("Run");
    assert_eq!(act(&r, 1).name, "Run");
    assert_eq!(plan(&r)[1], ("Run".into(), 0, 555, 60));
    // how long
    on_line(&mut r, "Run", "+");
    assert_eq!((act(&r, 1).minutes(), plan(&r)[1].3), (75, 75));
    type_on(&mut r, "Run", "1h 15m", "45m");
    assert_eq!((act(&r, 1).minutes(), plan(&r)[1].3), (45, 45));
    // how often
    r.click("Now and then");
    assert_eq!(act(&r, 1).often, Often::Rare);
    r.click("On set days");
    assert_eq!(act(&r, 1).often, Often::Days);
    r.click("Every day");
    assert_eq!(act(&r, 1).often, Often::Daily);
    // when
    r.click("Evening");
    assert_eq!((act(&r, 1).when, plan(&r).last().unwrap().clone()), (When::Evening, ("Run".into(), 0, 1020, 45)));
    assert!(r.has("Every day · evening"));
    r.click("At a set time");
    assert_eq!((act(&r, 1).when, act(&r, 1).at), (When::At, 780));
    assert!(plan(&r).contains(&("Run".into(), 0, 780, 45)));
    click_left(&mut r, "13:00");
    r.click("13:30");
    assert_eq!(act(&r, 1).at, 810);
    assert!(plan(&r).contains(&("Run".into(), 0, 810, 45)));
    r.click("Any time");
    assert_eq!(act(&r, 1).when, When::Any);
    // one of several
    r.click("Separate with commas: Chess, Puzzles, Racing");
    r.typing("Track, Hills, Track, ");
    assert_eq!(act(&r, 1).choices(), ["Track", "Hills"]);
    assert!(["Track", "Hills"].contains(&plan(&r)[1].0.as_str()));
    assert!(r.has("one of 2"));
    r.click("In one go");
    assert!(act(&r, 1).whole);
    // its color
    let dots = r.find("How often").top() - 17.0;
    r.click_at(pos2(376.0, dots));
    assert_eq!((act(&r, 1).color.as_str(), planner(&r).plan.sessions[1].color.as_str()), ("11", "11"));
    // Enter in its name closes it
    let at = left(&r, "Run").center();
    r.click_at(at);
    r.key(Key::Enter);
    assert!(!r.has("How often") && is_open(&r));
}

#[test]
fn set_weekdays_of_an_activity() {
    let mut r = clean(3, acts());
    click_left(&mut r, "Read");
    r.click("On set days");
    // all days at first; leave out tomorrow
    let y = r.find("Time of day").top() - 20.0;
    let wd = (today() + Duration::days(1)).weekday().num_days_from_sunday();
    r.click_at(pos2(50.0 + 28.0 + wd as f32 * 33.0, y));
    assert_eq!(act(&r, 2).weekdays, 127 ^ (1 << wd));
    let days: Vec<i64> = plan(&r).iter().filter(|s| s.0 == "Read").map(|s| s.1).collect();
    assert_eq!(days, [0, 2]);
}

#[test]
fn the_list_of_activities() {
    let mut r = clean(1, acts());
    let names = |r: &Rig| planner(r).cfg.acts.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    // switched off and on again
    let on = left(&r, "Study").left_center() + vec2(-23.0, 12.0);
    r.click_at(on);
    assert!(act(&r, 0).off);
    assert_eq!(plan(&r), want(&[("Exercise", 0, 480, 60), ("Read", 0, 555, 30)]));
    r.click_at(on);
    assert_eq!(plan(&r), usual(0));
    // a new one: its name can be typed right away, Enter is enough
    r.click("Add activity");
    r.typing("Call mom");
    r.key(Key::Enter);
    assert_eq!(names(&r), ["Study", "Exercise", "Read", "Call mom"]);
    assert_eq!(plan(&r).iter().filter(|s| s.0 == "Call mom").count(), 1);
    assert!(!r.has("How often"));
    // a color none of the others has
    assert!(planner(&r).cfg.acts[..3].iter().all(|a| a.color != act(&r, 3).color));
    // up, down, copy, away
    click_left(&mut r, "Read");
    r.click(icon::UP);
    assert_eq!(names(&r), ["Study", "Read", "Exercise", "Call mom"]);
    assert_eq!(plan(&r)[1].0, "Read");
    let down = r.find(icon::UP).center() + vec2(38.0, 0.0);
    r.click_at(down);
    assert_eq!(names(&r), ["Study", "Exercise", "Read", "Call mom"]);
    r.click(icon::COPY);
    assert_eq!(names(&r), ["Study", "Exercise", "Read", "Read", "Call mom"]);
    assert_ne!(act(&r, 2).id, act(&r, 3).id);
    r.ctrl(Key::A);
    r.typing("Write");
    assert_eq!(names(&r), ["Study", "Exercise", "Read", "Write", "Call mom"]);
    r.click("\u{e74d}  Remove");
    assert_eq!(names(&r), ["Study", "Exercise", "Read", "Call mom"]);
    // one without a name isn't planned, and is gone the next time
    let before = plan(&r);
    r.click("Add activity");
    assert!(r.has("needs a name"));
    assert_eq!(plan(&r), before);
    r.app.modal = None;
    r.settle();
    r.app.open_planner();
    r.settle();
    assert_eq!(names(&r).len(), 4);
    assert_eq!(plan(&r), before);
}

#[test]
fn more_settings() {
    let mut r = clean(1, acts());
    r.click("More settings");
    scroll_left(&mut r, -1000.0);
    on_line(&mut r, "Sessions", "−");
    assert_eq!(planner(&r).cfg.block, 45);
    type_on(&mut r, "Sessions", "45m", "2h");
    assert_eq!(planner(&r).cfg.block, 120);
    assert_eq!(plan(&r), want(&[("Study", 0, 480, 120), ("Exercise", 0, 615, 60), ("Read", 0, 690, 30)]));
    on_line(&mut r, "Breaks", "+");
    assert_eq!((planner(&r).cfg.brk, plan(&r)[1].2), (20, 620));
    type_on(&mut r, "Breaks", "20m", "none");
    assert_eq!((planner(&r).cfg.brk, plan(&r)[1].2), (0, 600));
    r.click("Spread out");
    assert!(planner(&r).cfg.spread && plan(&r).last().unwrap().2 > 960);
    r.click("Start early");
    assert!(!planner(&r).cfg.spread);
    r.click("Make each day different");
    assert!(planner(&r).cfg.vary);
    r.click("Make each day different");
    // around events, or not
    event(&mut r, "Dentist", 0, 480, 60);
    r.frames(3);
    assert_eq!(plan(&r)[0].2, 540);
    r.click("Plan around my events");
    assert_eq!((planner(&r).cfg.avoid, plan(&r)[0].2), (false, 480));
    r.click("And tasks that have a time"); // (doesn't matter now)
    assert!(planner(&r).cfg.tasks);
    r.click("Plan around my events");
    r.click("And tasks that have a time");
    assert!(!planner(&r).cfg.tasks);
    r.click("Replace what I planned before");
    assert!(!planner(&r).cfg.replace);
    assert!(r.has("Notify me"));
    r.click("More settings");
    assert!(!r.has("Notify me"));
}

/// What the planned events notify about: minutes before (or the calendar's default ones), and
/// whether they do at the end. They all have the same.
#[track_caller]
fn notifying(r: &Rig) -> (bool, Vec<i64>, bool) {
    let of = |e: &Event| (e.use_default_reminders, e.reminders.iter().map(|r| r.minutes).collect(), e.notify_end);
    let mut v: Vec<_> = r.app.buckets.values().flatten().filter(|e| e.planned).map(of).collect();
    v.dedup();
    assert_eq!(v.len(), 1, "{v:?}");
    v.remove(0)
}

#[test]
fn notify_me() {
    let mut r = clean(1, acts());
    let open_more = |r: &mut Rig| {
        r.app.open_planner();
        r.settle();
        scroll_left(r, -3000.0);
        if !r.has("Notify me") {
            r.click("More settings");
            scroll_left(r, -3000.0);
        }
    };
    let all = plan(&r);
    r.ctrl(Key::Enter);
    assert_eq!(notifying(&r), (false, vec![0], false));
    open_more(&mut r);
    assert!(r.has("Already in your calendar"));
    // when each starts and ends: the plan is the same, the events aren't
    r.click("When each ends");
    assert_eq!(planner(&r).cfg.notify, Notify { start: true, end: true, ..Default::default() });
    assert_eq!(plan(&r), all);
    assert!(r.has("Replaces 4 you planned before") && r.has("Update calendar"));
    // not updated, and the app was closed: the next time it's still to do
    r.key(Key::Escape);
    let saved = serde_json::to_string(&planner(&r).cfg).unwrap();
    r.app.planner = Some(PlanUi::new(serde_json::from_str(&saved).unwrap(), today()));
    open_more(&mut r);
    assert_eq!(plan(&r), all);
    assert!(r.has("Update calendar"));
    r.ctrl(Key::Enter);
    assert_eq!((notifying(&r), planned(&r)), ((false, vec![0], true), all.clone()));
    // with the calendar's default ones
    open_more(&mut r);
    assert!(r.has("Already in your calendar"));
    r.click("Calendar default: 10 minutes before");
    r.ctrl(Key::Enter);
    assert_eq!(notifying(&r), (false, vec![10, 0], true));
    // only those, and at the end: they stay the calendar's
    open_more(&mut r);
    assert!(r.has("Already in your calendar"));
    r.click("When each starts");
    r.ctrl(Key::Enter);
    assert_eq!(notifying(&r), (true, vec![], true));
    // another time
    open_more(&mut r);
    r.click("Add another");
    scroll_left(&mut r, -3000.0);
    assert_eq!(planner(&r).cfg.notify.more[0].minutes, 30, "(10 is there already)");
    on_line(&mut r, "before", icon::CLOSE);
    assert!(planner(&r).cfg.notify.more.is_empty() && r.has("Already in your calendar"));
    // none at all
    r.click("Calendar default: 10 minutes before");
    r.click("When each ends");
    r.ctrl(Key::Enter);
    assert_eq!(notifying(&r), (false, vec![], false));
    // Undo: the ones before that are back, and the window knows it
    r.click("Undo");
    assert_eq!(notifying(&r), (true, vec![], true));
    open_more(&mut r);
    assert!(planner(&r).cfg.notify == Notify::default() && r.has("Update calendar"));
    r.ctrl(Key::Enter);
    assert_eq!((notifying(&r), planned(&r)), ((false, vec![], false), all));
}

// ---------------------------------------------------------------------------
// The days

#[test]
fn shuffle_undo_redo() {
    let mut r = clean(3, acts());
    let first = plan(&r);
    r.click("\u{e72c}   Shuffle");
    let second = plan(&r);
    assert_eq!(second, first, "nothing about it is random");
    assert!(r.has("There's only one way to plan this"));
    assert_eq!(planner(&r).can_undo(), (false, false));
    // with some variation there are many
    let mut cfg = simple(3, acts());
    cfg.vary = true;
    open(&mut r, 7, cfg);
    let a = plan(&r);
    r.click("\u{e72c}   Shuffle");
    let b = plan(&r);
    r.key(Key::S);
    let c = plan(&r);
    assert!(a != b && b != c);
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), b);
    r.click(icon::UNDO);
    assert_eq!(plan(&r), a);
    r.ctrl(Key::Z); // (nothing more)
    assert_eq!(plan(&r), a);
    r.ctrl(Key::Y);
    assert_eq!(plan(&r), b);
    r.click(icon::REDO);
    assert_eq!(plan(&r), c);
    // settings can be undone too; a number clicked up quickly is one step
    on_line(&mut r, "Study", "+");
    on_line(&mut r, "Study", "+");
    assert_eq!(act(&r, 0).minutes(), 180);
    r.ctrl(Key::Z);
    assert_eq!((act(&r, 0).minutes(), plan(&r)), (120, c.clone()));
    r.click("Tomorrow");
    r.ctrl(Key::Z);
    assert_eq!((planner(&r).cfg.days, planner(&r).from, plan(&r)), (3, today(), c.clone()));
    // one day on its own
    let g = Grid::of(&r);
    let p = g.at(1, 1100);
    r.move_to(p);
    r.frames(3);
    let at = r.all(icon::REFRESH).into_iter().next_back().unwrap();
    assert!((at.center().x - p.x).abs() < g.col / 2.0, "the button is on the day under the mouse");
    r.click_at(at.center());
    let d = plan(&r);
    let of = |v: &[(String, i64, i64, i64)], day: i64| v.iter().filter(|s| s.1 == day).cloned().collect::<Vec<_>>();
    assert!(of(&c, 0) == of(&d, 0) && of(&c, 2) == of(&d, 2) && of(&c, 1) != of(&d, 1));
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), c);
}

#[test]
fn dragging_a_session() {
    let mut r = clean(2, acts());
    let g = Grid::of(&r);
    // two and a quarter hours later, grabbed anywhere
    r.drag(g.at(0, 500), g.at(0, 635));
    // (reading gives way, the exercise can stay)
    let after = plan(&r);
    assert_eq!(after[..4], want(&[("Read", 0, 510, 30), ("Exercise", 0, 555, 60), ("Study", 0, 615, 60), ("Study", 0, 675, 60)]));
    assert_eq!(after.iter().map(|s| s.3).sum::<i64>(), 420);
    let mut day: Vec<_> = after.iter().filter(|s| s.1 == 0).collect();
    day.sort_by_key(|s| s.2);
    assert!(day.windows(2).all(|w| w[0].2 + w[0].3 <= w[1].2), "nothing overlaps: {day:?}");
    assert_eq!(after.iter().filter(|s| s.1 == 1).count(), 4);
    assert!(planner(&r).plan.sessions.iter().filter(|s| s.keep).count() == 1 && r.has("1 kept"));
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), [usual(0), usual(1)].concat());
    // into a free time: nothing else moves
    r.drag(g.at(0, 500), g.at(0, 920));
    assert_eq!(plan(&r)[..4], want(&[("Exercise", 0, 555, 60), ("Read", 0, 630, 30), ("Study", 0, 675, 60), ("Study", 0, 900, 60)]));
    // it stays when the plan is made again
    r.key(Key::S);
    assert!(plan(&r).contains(&("Study".into(), 0, 900, 60)));
    r.ctrl(Key::Z);
    // to the other day
    r.drag(g.at(0, 920), g.at(1, 1000));
    assert_eq!(plan(&r).iter().filter(|s| s.1 == 0).count(), 3);
    assert!(plan(&r).contains(&("Study".into(), 1, 975, 60)), "{:?}", plan(&r));
    r.ctrl(Key::Z);
    // Esc while dragging puts it back, and the window stays open
    let before = plan(&r);
    r.drag_hold(g.at(0, 920), g.at(0, 1100));
    assert_eq!(r.cursor, CursorIcon::Grabbing);
    r.key(Key::Escape);
    assert!(is_open(&r) && planner(&r).drag.is_none());
    r.release();
    assert_eq!(plan(&r), before);
    assert!(is_open(&r) && !menu_open(&r));
    // not out of the day
    r.drag(g.at(0, 920), pos2(g.at(0, 0).x, 890.0));
    assert!(plan(&r).contains(&("Study".into(), 0, 1140, 60)));
}

#[test]
fn stretching_a_session() {
    let mut r = clean(1, acts());
    let g = Grid::of(&r);
    let edge = |m: i64, up: f32| g.at(0, m) + vec2(0.0, up);
    r.move_to(edge(540, -4.0));
    r.frames(2);
    assert_eq!(r.cursor, CursorIcon::ResizeVertical);
    // the lower edge, half an hour down: the next one gives way
    r.drag(edge(540, -4.0), edge(570, -4.0));
    assert!(plan(&r)[0] == ("Study".into(), 0, 480, 90) && plan(&r)[1].2 >= 570, "{:?}", plan(&r));
    // shorter again: the rest doesn't come back somewhere else
    r.drag(edge(570, -4.0), edge(525, -4.0));
    assert_eq!(plan(&r)[0], ("Study".into(), 0, 480, 45));
    r.key(Key::S);
    let study: i64 = plan(&r).iter().filter(|s| s.0 == "Study").map(|s| s.3).sum();
    assert_eq!(study, 105, "{:?}", plan(&r));
    // never shorter than a quarter of an hour
    r.drag(edge(525, -4.0), edge(300, 0.0));
    assert_eq!(plan(&r)[0], ("Study".into(), 0, 480, 15));
    // the upper edge
    let mut r = clean(1, acts());
    r.drag(edge(675, 4.0), edge(645, 4.0));
    let after = plan(&r);
    assert!(after.contains(&("Study".into(), 0, 645, 90)), "the end stays: {after:?}");
    let read = after.iter().find(|s| s.0 == "Read").unwrap();
    assert!(read.2 + read.3 <= 645 || read.2 >= 735, "it gives way: {after:?}");
}

#[test]
fn the_menu_of_a_session() {
    let mut r = clean(1, acts());
    let g = Grid::of(&r);
    r.click_at(g.at(0, 580));
    assert!(menu_open(&r) && r.has("09:15 – 10:15  ·  1h") && r.has("Take it out"));
    // next to the mouse
    let menu = r.find("Take it out");
    assert!((menu.left() - g.at(0, 580).x).abs() < 80.0, "{menu:?}");
    // longer
    let plus = r.find("Length").center();
    let plus = r.all("+").into_iter().filter(|x| (x.center().y - plus.y).abs() < 9.0).max_by(|a, b| a.left().total_cmp(&b.left())).unwrap();
    r.click_at(plus.center());
    assert_eq!(plan(&r)[1], ("Exercise".into(), 0, 555, 75));
    assert!(menu_open(&r) && planner(&r).plan.sessions[1].keep, "what's changed by hand stays");
    // Ctrl+Z works with the menu open
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), usual(0));
    r.click("Keep when shuffling");
    assert!(planner(&r).plan.sessions[1].keep);
    r.click("Keep when shuffling");
    assert!(!planner(&r).plan.sessions[1].keep);
    // something else instead
    r.click("Change to");
    r.click("Read");
    assert_eq!(plan(&r)[1], ("Read".into(), 0, 555, 60));
    assert!(!menu_open(&r) && is_open(&r));
    r.ctrl(Key::Z);
    // to its settings
    r.click_at(g.at(0, 580));
    r.click("Edit this activity");
    assert!(!menu_open(&r) && r.has("How often"));
    // Esc and clicking elsewhere only close the menu
    r.click_at(g.at(0, 580));
    r.key(Key::Escape);
    assert!(!menu_open(&r) && is_open(&r));
    let before = plan(&r);
    r.click_at(g.at(0, 580));
    r.click_at(g.at(0, 1100));
    assert!(!menu_open(&r) && is_open(&r) && planner(&r).slot.is_none());
    assert_eq!(plan(&r), before);
    // out with it: by the menu, by the keyboard, after a right click
    r.click_at(g.at(0, 580));
    r.click("Take it out");
    assert_eq!(plan(&r).len(), 3);
    assert!(r.has("1 taken out") && r.has("taken out"));
    r.key(Key::S);
    assert!(!plan(&r).iter().any(|s| s.0 == "Exercise"), "it doesn't come back by itself");
    r.right_click_at(g.at(0, 500));
    assert!(menu_open(&r));
    r.key(Key::Delete);
    assert!(!menu_open(&r) && !plan(&r).iter().any(|s| s.2 == 480));
    // let go of all that: back to the usual
    r.click(&format!("2 taken out   {}", icon::CLOSE));
    r.key(Key::S);
    assert_eq!(plan(&r), usual(0));
}

#[test]
fn one_of_several_choices() {
    let mut a = acts();
    a[1].options = "Run, Swim, Bike".into();
    let mut r = clean(1, a);
    let g = Grid::of(&r);
    let now = plan(&r)[1].0.clone();
    assert!(["Run", "Swim", "Bike"].contains(&now.as_str()));
    r.click_at(g.at(0, 580));
    r.click("Change to");
    let other = if now == "Swim" { "Bike" } else { "Swim" };
    r.click(other);
    assert_eq!(plan(&r)[1], (other.into(), 0, 555, 60));
    assert!(planner(&r).plan.sessions[1].keep);
}

#[test]
fn adding_by_clicking() {
    let mut r = clean(1, acts());
    let g = Grid::of(&r);
    event(&mut r, "Dentist", 0, 960, 60);
    r.frames(3);
    // the mouse shows where it would go
    r.move_to(g.at(0, 850));
    r.frames(2);
    assert!(r.has("+  14:00"), "{:?}", r.texts().iter().map(|t| &t.0).collect::<Vec<_>>());
    r.click_at(g.at(0, 850));
    assert!(menu_open(&r) && r.has("Add at 14:00"));
    r.click("Exercise");
    assert!(plan(&r).contains(&("Exercise".into(), 0, 840, 60)) && !menu_open(&r));
    // up to the event, not into it
    r.click_at(g.at(0, 940));
    r.click("Study");
    let new = plan(&r).into_iter().find(|s| s.2 >= 900).unwrap();
    assert!(new.0 == "Study" && new.2 + new.3 <= 960, "{new:?}");
    // dragged over: exactly that long
    r.drag(g.at(0, 1036), g.at(0, 1125));
    assert!(menu_open(&r) && r.has("17:15 – 18:45  ·  1h 30m"));
    r.click("Read");
    assert!(plan(&r).contains(&("Read".into(), 0, 1035, 90)));
    // it's all still there after another shuffle
    r.key(Key::S);
    assert!(plan(&r).contains(&("Read".into(), 0, 1035, 90)) && plan(&r).contains(&("Exercise".into(), 0, 840, 60)));
    // nothing goes over an event or into the past
    r.click_at(g.at(0, 990));
    assert!(!menu_open(&r));
    r.click(icon::DELETE);
    NOW.set(today().and_hms_opt(18, 50, 0));
    r.frames(3);
    r.click_at(g.at(0, 1120));
    assert!(!menu_open(&r));
    r.click_at(g.at(0, 1160));
    assert!(menu_open(&r) && r.has("Add at 19:15"));
}

#[test]
fn taking_everything_out() {
    let mut r = clean(2, acts());
    let before = plan(&r);
    let g = Grid::of(&r);
    r.click(icon::DELETE);
    assert!(plan(&r).is_empty() && r.has("It's all empty now") && r.has("Nothing to add"));
    // it can be filled by hand
    r.click_at(g.at(1, 610));
    r.click("Study");
    assert_eq!(plan(&r), want(&[("Study", 1, 600, 60)]));
    r.ctrl(Key::Z);
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), before);
    // or planned again: all of it, or around what was put in by hand
    r.click(icon::DELETE);
    r.key(Key::S);
    assert_eq!(plan(&r).len(), 8);
    r.click(icon::DELETE);
    r.click_at(g.at(1, 610));
    r.click("Study");
    r.key(Key::S);
    let v = plan(&r);
    assert!(v.len() == 8 && v.contains(&("Study".into(), 1, 600, 60)), "{v:?}");
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), want(&[("Study", 1, 600, 60)]));
    // or only one of the days
    r.move_to(g.at(0, 700));
    r.frames(2);
    r.click(icon::REFRESH);
    let v = plan(&r);
    assert_eq!((v.iter().filter(|s| s.1 == 0).count(), v.iter().filter(|s| s.1 == 1).count()), (4, 1), "{v:?}");
}

/// What was taken out one by one stays out, as long as there's something left.
#[test]
fn taking_out_the_last_one() {
    let mut r = clean(1, vec![Activity::new("Exercise", 1.0, Often::Daily, When::Any, "2"), Activity::new("Read", 1.0, Often::Daily, When::Any, "5")]);
    let take = |r: &mut Rig, name: &str| {
        let at = r.all(name).into_iter().max_by(|a, b| a.left().total_cmp(&b.left())).unwrap().center();
        r.click_at(at);
        r.key(Key::Delete);
    };
    take(&mut r, "Exercise");
    assert_eq!(plan(&r), want(&[("Read", 0, 555, 60)]));
    r.key(Key::S);
    assert!(plan(&r).iter().all(|s| s.0 == "Read") && r.has("1 taken out"));
    take(&mut r, "Read");
    assert!(plan(&r).is_empty() && r.has("It's all empty now"));
    r.key(Key::S);
    assert_eq!(plan(&r).len(), 2);
}

/// When nothing is planned, it says why and what can be done about it.
#[test]
fn an_empty_day() {
    let study = |when| Activity::new("Study", 1.0, Often::Daily, when, "9");
    let mut r = clean(1, vec![study(When::Morning)]);
    NOW.set(today().and_hms_opt(13, 0, 0));
    r.frames(3);
    assert!(plan(&r).is_empty() && r.has("It's too late for these today") && r.has("the morning is over"));
    r.click("Plan tomorrow");
    assert_eq!((planner(&r).from, plan(&r)), (today() + Duration::days(1), want(&[("Study", 1, 480, 60)])));
    // the whole day is taken
    let mut r = clean(1, vec![study(When::Any)]);
    event(&mut r, "Conference", 0, 360, 900);
    r.frames(3);
    assert!(plan(&r).is_empty() && r.has("Nothing fits in") && r.has("no room left"));
    // enough was planned (and done) earlier today
    let mut cfg = simple(1, vec![study(When::Any)]);
    cfg.max_day = 120;
    let mut r = clean(1, acts());
    let d = today();
    r.app.insert_local(Event { id: "done".into(), cal_id: CAL.into(), title: "Read".into(), start: local_at(d, 480), end: local_at(d, 600), planned: true, ..Default::default() });
    open(&mut r, 11, cfg);
    assert!(plan(&r).is_empty() && r.has("The 2h for this day are used up") && r.has("over the limit"));
    // nothing on the list, or all of it is switched off
    let mut off = study(When::Any);
    off.off = true;
    let mut r = clean(1, vec![off]);
    assert!(plan(&r).is_empty() && r.has("Nothing to plan yet"));
    // it's not one of its weekdays
    let mut set = study(When::Any);
    (set.often, set.weekdays) = (Often::Days, 1 << today().succ_opt().unwrap().weekday().num_days_from_sunday());
    open(&mut r, 7, simple(1, vec![set]));
    assert!(plan(&r).is_empty() && r.has("Nothing comes up this time"));
}

/// Something that only comes up on some days does come up if the day would be empty without it.
#[test]
fn no_empty_plan_by_chance() {
    let mut r = clean(1, acts());
    for seed in 1..60 {
        let mut cfg = simple(1, vec![Activity::new("Draw", 1.0, Often::Some, When::Any, "6"), Activity::new("Paint", 1.0, Often::Rare, When::Any, "3")]);
        (cfg.vary, cfg.seed) = (true, seed);
        open(&mut r, 7, cfg);
        assert!(!plan(&r).is_empty(), "seed {seed}");
        r.key(Key::S);
        assert!(!plan(&r).is_empty(), "seed {seed}, shuffled");
        // the first time ever, in the middle of the day
        open(&mut r, 13, PlanSettings { seed, ..Default::default() });
        assert!(!plan(&r).is_empty(), "seed {seed}, the first time");
    }
}

// ---------------------------------------------------------------------------
// Into the calendar and back

#[test]
fn adding_to_the_calendar() {
    let mut r = clean(2, acts());
    let all = plan(&r);
    r.click("Add 8 events to calendar");
    assert!(!is_open(&r));
    assert_eq!(planned(&r), all);
    assert!(r.has("Added 8 events"));
    // opened again: the same plan, and nothing to do
    r.app.open_planner();
    r.settle();
    assert_eq!(plan(&r), all);
    assert!(r.has("Already in your calendar"));
    r.ctrl(Key::Enter);
    assert!(is_open(&r), "nothing to add");
    // only the difference is sent
    let g = Grid::of(&r);
    r.drag(g.at(0, 500), g.at(0, 920));
    assert!(r.has("Replaces one you planned before") && r.has("Update calendar"));
    let (new, old) = planner(&r).changes();
    assert_eq!((new.len(), old.len()), (1, 1));
    let changed = plan(&r);
    r.ctrl(Key::Enter);
    assert!(!is_open(&r));
    assert_eq!(planned(&r), changed);
    // Undo: the calendar has the first plan again, and the window still has the changed one
    r.click("Undo");
    assert_eq!(planned(&r), all);
    r.app.open_planner();
    r.settle();
    assert_eq!(plan(&r), changed);
    assert!(r.has("Update calendar"));
    // a whole new plan replaces the old one
    r.click("Add activity");
    r.typing("Write");
    r.key(Key::Enter);
    r.ctrl(Key::Enter);
    assert_eq!(planned(&r), plan(&r));
    assert_eq!(planned(&r).iter().filter(|s| s.0 == "Write").count(), 2);
    // and one that is empty takes everything out
    r.app.open_planner();
    r.settle();
    r.click(icon::DELETE);
    assert!(r.has("Removes 10 you planned before"));
    r.click("Update calendar");
    assert!(planned(&r).is_empty() && r.has("Removed 10 events"));
}

#[test]
fn keeping_what_was_planned_before() {
    let mut r = clean(1, acts());
    r.ctrl(Key::Enter);
    assert_eq!(planned(&r), usual(0));
    r.app.open_planner();
    r.settle();
    r.click("More settings");
    r.click("Replace what I planned before");
    // now they are events like any other, and it plans around them
    let v = plan(&r);
    assert!(v.iter().all(|s| s.2 >= 750), "{v:?}");
    assert!(r.has("Add 4 events to calendar"));
    r.ctrl(Key::Enter);
    assert_eq!(planned(&r).len(), 8);
}

#[test]
fn a_failed_add_is_taken_back() {
    let mut r = clean(1, acts());
    r.ctrl(Key::Enter);
    let first = planned(&r);
    r.app.open_planner();
    r.settle();
    let g = Grid::of(&r);
    r.drag(g.at(0, 500), g.at(0, 920));
    let mine = plan(&r);
    let ids = |r: &Rig| r.app.buckets.values().flatten().filter(|e| e.planned).cloned().collect::<Vec<Event>>();
    let before = ids(&r);
    r.ctrl(Key::Enter);
    let after = ids(&r);
    let added: Vec<String> = after.iter().filter(|e| before.iter().all(|b| b.id != e.id)).map(|e| e.id.clone()).collect();
    let removed: Vec<Event> = before.iter().filter(|e| after.iter().all(|b| b.id != e.id)).cloned().collect();
    assert_eq!((added.len(), removed.len()), (1, 1));
    // Google says no
    r.app.on_plan_added(CAL.into(), added, removed, Err(("Google Calendar error 500: Backend Error".into(), true)));
    r.settle();
    assert_eq!(planned(&r), first);
    assert!(r.has("Couldn't add the plan") && r.has("Your calendar is as it was"));
    r.app.open_planner();
    r.settle();
    assert_eq!(plan(&r), mine, "the plan is still there");
    assert!(r.has("Update calendar"));
}

#[test]
fn says_that_it_is_adding_until_it_is_done() {
    let mut r = clean(1, acts());
    // (the demo adds it at once: pretend that Google takes its time)
    let say = r.on_its_way(CAL);
    r.app.plan_cal = Some(CAL.into());
    r.app.notify_busy("Adding 4 events…".into());
    let long_ago = Instant::now() - StdDuration::from_secs(20);
    r.app.toast.as_mut().unwrap().at = long_ago;
    r.frames(3);
    assert!(r.has("Adding 4 events…") && r.has("Saving…"));
    // (not twice)
    r.ctrl(Key::Enter);
    assert!(planned(&r).is_empty());
    say.send(Msg::PlanAdded { cal: CAL.into(), added: vec!["a".into(); 4], removed: vec![], result: Ok(()) }).unwrap();
    r.arrived();
    assert!(r.has("Added 4 events") && !r.has("Adding 4 events…"));
    // the others go away by themselves
    r.app.toast.as_mut().unwrap().at = long_ago;
    r.frames(3);
    assert!(!r.has("Added 4 events"));
}

#[test]
fn closing_waits_for_what_is_on_its_way() {
    let mut r = clean(1, acts());
    let after = |r: &mut Rig, seconds: u64| r.app.closed(StdDuration::from_secs(seconds));
    r.app.on_close(None);
    assert_eq!(after(&mut r, 0), Closed::Exit);
    // a plan is on its way
    let send = |r: &mut Rig, result| {
        let say = r.on_its_way(CAL);
        r.app.plan_cal = Some(CAL.into());
        r.app.on_close(None);
        assert_eq!((after(r, 0), after(r, 90)), (Closed::Wait, Closed::Wait));
        say.send(Msg::PlanAdded { cal: CAL.into(), added: vec![], removed: vec![], result }).unwrap();
        loop {
            match after(r, 91) {
                Closed::Wait => std::thread::sleep(StdDuration::from_millis(2)),
                x => return x,
            }
        }
    };
    assert_eq!(send(&mut r, Ok(())), Closed::Exit);
    // it didn't get there: say so, once
    assert_eq!(send(&mut r, Err(("Network error: dns".into(), true))), Closed::Show);
    r.frames(3);
    assert!(r.has("Couldn't add the plan: no internet connection"));
    r.app.on_close(None);
    assert_eq!(after(&mut r, 0), Closed::Exit);
    // (not forever)
    let _say = r.on_its_way(CAL);
    assert_eq!(after(&mut r, 900), Closed::Exit);
    assert_eq!(r.app.changes.count(), 0);
}

#[test]
fn a_sync_in_the_middle_of_adding() {
    let mut r = clean(1, acts());
    r.ctrl(Key::Enter);
    let all = planned(&r);
    assert_eq!(all.len(), 4);
    // Google doesn't have all of it yet
    let say = r.on_its_way(CAL);
    r.app.plan_cal = Some(CAL.into());
    let sync = |r: &mut Rig, mark| {
        let (generation, months) = (r.app.generation, vec![ym_of(today())]);
        r.app.tx.send(Msg::Events { cal_id: CAL.into(), months, generation, mark, result: Ok(vec![]) }).unwrap();
        r.frames(2);
    };
    let before = r.app.changes.mark(CAL);
    sync(&mut r, before);
    assert_eq!(planned(&r), all);
    // and now it's done
    let ids = r.app.buckets.values().flatten().filter(|e| e.planned).map(|e| e.id.clone()).collect();
    say.send(Msg::PlanAdded { cal: CAL.into(), added: ids, removed: vec![], result: Ok(()) }).unwrap();
    r.arrived();
    assert!(r.app.plan_cal.is_none());
    // (this was read before it was)
    sync(&mut r, before);
    assert_eq!(planned(&r), all);
    let now = r.app.changes.mark(CAL);
    sync(&mut r, now);
    assert!(planned(&r).is_empty());
}

#[test]
fn something_comes_up_later() {
    let mut r = clean(1, acts());
    r.ctrl(Key::Enter);
    let first = planned(&r);
    event(&mut r, "Dentist", 0, 570, 30);
    r.app.open_planner();
    r.settle();
    // it's shown as it is, with a note
    assert_eq!(plan(&r), first);
    assert!(r.has("An event came up at the same time as Exercise.") && r.has("Already in your calendar"));
    r.click("Move it");
    let v = plan(&r);
    let ex = v.iter().find(|s| s.0 == "Exercise").unwrap();
    assert!((ex.2 >= 600 || ex.2 + ex.3 <= 570) && ex.3 == 60, "{v:?}");
    assert_eq!(v.iter().filter(|s| first.contains(s)).count(), 3, "the others stay");
    assert!(!r.has("came up") && r.has("Update calendar"));
    r.ctrl(Key::Z);
    assert_eq!(plan(&r), first);
    // or it's fine that way
    let x = r.all(icon::CLOSE).into_iter().max_by(|a, b| a.top().total_cmp(&b.top())).unwrap();
    r.click_at(x.center());
    assert!(!r.has("came up") && r.has("Already in your calendar"));
    // a second event is mentioned again
    event(&mut r, "Call", 0, 480, 30);
    r.frames(3);
    assert!(r.has("An event came up at the same time as Study."));
}

#[test]
fn another_calendar() {
    let mut r = clean(1, acts());
    let before = plan(&r);
    r.click("Alex Doe");
    r.click("Work");
    assert_eq!(planner(&r).cfg.calendar.as_deref(), Some("work"));
    assert_eq!(plan(&r), before, "that doesn't change the plan");
    r.ctrl(Key::Enter);
    assert!(r.app.buckets.iter().filter(|(k, _)| k.0 == "work").flat_map(|b| b.1).filter(|e| e.planned).count() == 4);
    // (only what's in that calendar is replaced)
    r.app.open_planner();
    r.settle();
    assert!(r.has("Already in your calendar"));
    r.click("Work");
    r.click("Family");
    assert!(plan(&r).iter().all(|s| s.2 >= 750) && r.has("Add 4 events to calendar"));
}

// ---------------------------------------------------------------------------
// Everything around it

#[test]
fn closing_it() {
    let mut r = clean(1, acts());
    let g = Grid::of(&r);
    r.drag(g.at(0, 500), g.at(0, 920));
    let mine = plan(&r);
    // with a dropdown or a menu open, Esc and clicks outside only close that
    let boxes = [("the start", on_the_line(&r, "Hours", "08:00")), ("the calendar", r.find("Alex Doe").center())];
    for (what, at) in boxes {
        r.click_at(at);
        assert!(menu_open(&r), "{what}");
        r.key(Key::Escape);
        assert!(!menu_open(&r) && is_open(&r), "{what}");
        r.click_at(at);
        r.click_at(pos2(8.0, 500.0));
        assert!(!menu_open(&r) && is_open(&r), "{what}");
    }
    r.key(Key::Escape);
    assert!(!is_open(&r));
    // it's still there
    r.key(Key::L);
    assert!(is_open(&r));
    assert_eq!(plan(&r), mine);
    r.click_at(pos2(8.0, 500.0));
    assert!(!is_open(&r));
    r.click("\u{e823}   Plan my days");
    assert!(is_open(&r));
    assert_eq!(plan(&r), mine);
    r.click(icon::CLOSE);
    assert!(!is_open(&r));
}

#[test]
fn the_calendar_changes_while_it_is_open() {
    let mut r = clean(1, acts());
    event(&mut r, "Dentist", 0, 540, 60);
    r.frames(3);
    let v = plan(&r);
    assert!(v.iter().all(|s| s.2 + s.3 <= 525 || s.2 >= 615), "with a break before and after it: {v:?}");
    r.app.remove_local(&(CAL.into(), "Dentist".into()));
    r.frames(3);
    assert_eq!(plan(&r), usual(0));
    // after changes by hand, only what's in the way moves
    let g = Grid::of(&r);
    r.drag(g.at(0, 640), g.at(0, 1000));
    let mine = plan(&r);
    event(&mut r, "Dentist", 0, 555, 60);
    r.frames(3);
    let v = plan(&r);
    let moved: Vec<_> = v.iter().filter(|s| !mine.contains(s)).collect();
    assert!(moved.len() == 1 && moved[0].0 == "Exercise", "{v:?}");
    // an event that says it's free, or was declined, isn't in the way
    let d = today();
    let free = Event { id: "free".into(), cal_id: CAL.into(), title: "Maybe".into(), start: local_at(d, 480), end: local_at(d, 540), transparent: true, ..Default::default() };
    r.app.insert_local(free);
    r.frames(3);
    assert_eq!(plan(&r), v);
    // as it gets later, what's over is gone, and what hasn't started moves on
    let mut r = clean(1, acts());
    NOW.set(today().and_hms_opt(10, 20, 0));
    r.frames(3);
    let v = plan(&r);
    assert!(v.iter().all(|s| s.2 >= 620), "{v:?}");
}

#[test]
fn late_in_the_day() {
    let mut r = clean(1, acts());
    NOW.set(today().and_hms_opt(19, 40, 0));
    r.frames(3);
    assert!(plan(&r).is_empty() && r.has("There's not much left of today"));
    r.click("Plan tomorrow");
    assert_eq!((planner(&r).from, plan(&r)), (today() + Duration::days(1), usual(1)));
    // opened that late, it starts with tomorrow
    r.app.modal = None;
    r.app.planner = Some(PlanUi::new(simple(1, acts()), today()));
    r.app.planner.as_mut().unwrap().cfg.number();
    r.app.open_planner();
    r.settle();
    assert_eq!((planner(&r).from, plan(&r)), (today() + Duration::days(1), usual(1)));
}

#[test]
fn days_that_run_past_midnight() {
    let mut cfg = simple(2, acts());
    (cfg.day_start, cfg.day_end) = (1080, 120); // 18:00 to 2:00
    cfg.acts[0].hours = 5.0;
    let mut r = clean(1, acts());
    open(&mut r, 7, cfg);
    let v = plan(&r);
    assert!(v.iter().any(|s| s.2 < 120) && v.iter().all(|s| s.2 >= 1080 || s.2 + s.3 <= 120), "{v:?}");
    assert_eq!(planner(&r).plan.days.len(), 2);
    // and they are drawn under the evening they belong to
    let g = Grid::of(&r);
    let late = v.iter().find(|s| s.1 == 1 && s.2 < 120).unwrap().clone();
    r.click_at(g.at(0, late.2 + 1440 + 10));
    assert!(menu_open(&r) && r.has(&format!("{} – ", fmt_minutes(late.2 as u32, true))));
}

#[test]
fn the_note_about_the_limit() {
    let mut cfg = simple(1, acts());
    cfg.max_day = 60;
    let mut r = clean(1, acts());
    open(&mut r, 7, cfg.clone());
    assert!(r.has("Today everything takes 3h 30m, but the most is 1h a day"));
    r.click("Plan up to 3h 30m");
    assert_eq!((planner(&r).cfg.max_day, plan(&r)), (210, usual(0)));
    assert!(!r.has("everything takes"));
    r.ctrl(Key::Z);
    assert_eq!(planner(&r).cfg.max_day, 60);
    assert!(r.has("everything takes"));
    // or it's fine this way
    let x = r.all(icon::CLOSE).into_iter().max_by(|a, b| a.top().total_cmp(&b.top())).unwrap();
    r.click_at(x.center());
    assert!(!r.has("everything takes") && planner(&r).cfg.max_day == 60);
    // more than there's time for: it suggests what fits
    cfg.acts[0].hours = 16.0;
    cfg.limit_ok = 0;
    open(&mut r, 7, cfg);
    assert!(r.has("Today everything takes 17h 30m"));
    let t = r.texts().into_iter().find(|t| t.0.starts_with("Plan up to")).unwrap();
    assert!(t.0 == "Plan up to 9h 30m" || t.0 == "Plan up to 10h", "{}", t.0);
    r.click_at(t.1.center());
    let sum: i64 = plan(&r).iter().map(|s| s.3).sum();
    assert!(sum >= 540, "{sum}");
}

#[test]
fn paging_through_many_days() {
    let mut r = clean(20, acts());
    let first = |r: &Rig| r.has(&(today()).format("%a %-d").to_string());
    assert!(first(&r) && planner(&r).page == 0);
    r.move_to(pos2(800.0, 500.0));
    let n = crate::plangrid::columns(1200.0 - 454.0);
    let next = r.all(icon::RIGHT).into_iter().filter(|x| x.left() > 440.0 && x.top() > 80.0).min_by(|a, b| a.left().total_cmp(&b.left())).unwrap().center();
    r.click_at(next);
    assert_eq!(planner(&r).page, n);
    assert!(!first(&r));
    for _ in 0..5 {
        r.click_at(next);
    }
    assert_eq!(planner(&r).page, 20 - n, "the last page is full");
    let last = today() + Duration::days(19);
    assert!(r.has(&last.format("%a %-d").to_string()));
    // what's on the page can be changed like on the first one
    let g = Grid::of(&r);
    r.click_at(g.at(n - 1, 500));
    r.click("Take it out");
    assert_eq!(plan(&r).iter().filter(|s| s.1 == 19).count(), 3);
    for _ in 0..5 {
        r.click_at(next - vec2(34.0, 0.0));
    }
    assert!(first(&r) && planner(&r).page == 0);
}

#[test]
fn a_narrow_window() {
    let mut r = Rig::new(700.0, 640.0, true);
    r.app.toast = None;
    r.app.buckets.clear();
    open(&mut r, 7, simple(1, acts()));
    assert!(r.has("What and when") && r.has("Add activity") && !r.has("Shuffle"));
    r.click("The plan");
    assert!(!r.has("Add activity") && r.has("Shuffle"));
    let s = r.find("Exercise").center();
    r.click_at(s);
    r.click("Edit this activity");
    assert!(r.has("How often") && !r.has("Shuffle"), "over to the settings");
    r.click("Add 4");
    assert_eq!(planned(&r), usual(0));
}

#[test]
fn planning_a_day_from_the_calendar() {
    let mut r = clean(1, acts());
    r.key(Key::Escape);
    let day = r.app.visible_days().into_iter().rfind(|d| *d >= today()).unwrap();
    // a right click on the date above its column
    let at = r.all(&day.day().to_string()).into_iter().max_by(|a, b| a.height().total_cmp(&b.height())).unwrap();
    r.right_click_at(at.center());
    r.click("Plan this day");
    assert!(is_open(&r));
    assert_eq!((planner(&r).from, planner(&r).cfg.days), (day, 1));
    assert_eq!(plan(&r), usual((day - today()).num_days()));
}

#[test]
fn hebrew_names() {
    let mut r = clean(1, vec![Activity::new("ללמוד", 1.0, Often::Daily, When::Any, "9")]);
    assert_eq!(plan(&r), want(&[("ללמוד", 0, 480, 60)]));
    r.click("Add activity");
    r.typing("לצייר");
    r.key(Key::Enter);
    assert_eq!(act(&r, 1).name, "לצייר");
    r.ctrl(Key::Enter);
    assert_eq!(planned(&r), want(&[("ללמוד", 0, 480, 60), ("לצייר", 0, 555, 60)]));
}

#[test]
fn typing_and_esc() {
    let mut cfg = simple(1, acts());
    cfg.vary = true;
    let mut r = clean(1, acts());
    open(&mut r, 7, cfg);
    let before = plan(&r);
    // letters in a name aren't shortcuts
    click_left(&mut r, "Exercise");
    let at = left(&r, "Exercise").center();
    r.click_at(at);
    r.key(Key::S);
    r.typing("s");
    assert_eq!(planner(&r).rolls, 0);
    assert_eq!(plan(&r).len(), before.len());
    // Esc leaves the field, and only then the window
    r.key(Key::Escape);
    assert!(is_open(&r), "the first Esc only leaves the name");
    r.key(Key::Escape);
    assert!(!is_open(&r));
    // the same for a number that's being typed
    r.app.open_planner();
    r.settle();
    on_line(&mut r, "At most", "10h");
    r.typing("4");
    r.key(Key::Escape);
    assert!(is_open(&r));
    assert_eq!(planner(&r).cfg.max_day, 600, "Esc keeps the old number");
}

#[test]
fn scrolling_the_days() {
    let mut cfg = simple(1, acts());
    (cfg.day_start, cfg.day_end) = (0, 0); // the whole day
    let mut r = clean(1, acts());
    open(&mut r, 7, cfg);
    assert_eq!(plan(&r)[0].2, 420);
    let g = Grid::of(&r);
    // it opens at the first session
    let first = g.at(0, 420).y;
    assert!((130.0..260.0).contains(&first), "{first}");
    r.move_to(g.at(0, 800));
    r.wheel(-80.0);
    let g2 = Grid::of(&r);
    assert!((g.at(0, 420).y - g2.at(0, 420).y - 80.0).abs() < 2.0);
    r.wheel(80.0);
    // held at the lower edge it scrolls along, to the end of the day
    r.drag_hold(g.at(0, 450), pos2(800.0, 800.0));
    r.frames(120);
    r.release();
    let last = plan(&r).into_iter().last().unwrap();
    assert!(last.0 == "Study" && last.2 + last.3 == 1440, "{last:?}");
}

#[test]
#[ignore]
fn planner_speed() {
    for (w, h) in [(1250.0, 820.0), (1920.0, 1040.0), (2560.0, 1400.0)] {
        let mut r = Rig::new(w, h, true);
        let c = pos2(w / 2.0, h / 2.0);
        r.speed("calendar only", c - vec2(200.0, 100.0), c + vec2(200.0, 100.0));
        for days in [1, 7, 62] {
            open(&mut r, 5, PlanSettings { days, day_start: 330, day_end: 1260, max_day: 360, acts: sample_acts(), ..Default::default() });
            r.shot(&format!("plan-{w}-{days}"));
            r.speed(&format!("planner, {days} days"), c - vec2(200.0, 100.0), c + vec2(200.0, 100.0));
            r.speed_of(&format!("planner, {days} days, all of it"), c - vec2(200.0, 100.0), c + vec2(200.0, 100.0), true);
            r.app.modal = None;
            r.settle();
        }
        NOW.set(None);
    }
}

/// Pictures of the window in all kinds of states, to look at.
#[test]
#[ignore]
fn planner_looks() {
    let cfg = |days| PlanSettings { days, day_start: 330, day_end: 1260, max_day: 600, acts: sample_acts(), seed: 7, ..Default::default() };
    for (dark, w, h) in [(true, 1250.0, 820.0), (false, 1920.0, 1040.0)] {
        let mut r = Rig::new(w, h, dark);
        let name = |s: &str| format!("look-{}-{s}", w as i32);
        r.app.toast = None;
        open(&mut r, 11, cfg(1));
        r.shot(&name("day"));
        r.click("Gaming");
        r.shot(&name("card"));
        r.click("Gaming");
        r.wheel(-800.0);
        r.click("More settings");
        r.wheel(-800.0);
        r.shot(&name("more"));
        r.click("More settings");
        r.wheel(1600.0);
        r.click(icon::CALENDAR);
        r.shot(&name("date"));
        r.key(Key::Escape);
        click_left(&mut r, "05:30");
        r.shot(&name("start"));
        r.key(Key::Escape);
        click_left(&mut r, "21:00");
        r.shot(&name("end"));
        r.key(Key::Escape);
        // a session's menu
        let s = r.app.planner.as_ref().unwrap().plan.sessions.iter().max_by_key(|s| s.minutes()).unwrap().title.clone();
        r.click(&s);
        r.shot(&name("menu"));
        r.click("Change to");
        r.shot(&name("change"));
        r.key(Key::Escape);
        assert!(is_open(&r) && !menu_open(&r));
        r.click("Next 7 days");
        r.shot(&name("week"));
        r.app.modal = None;
    }
    // Hebrew
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    let mut acts = vec![
        Activity::new("ללמוד", 3.0, Often::Daily, When::Any, "9"),
        Activity::new("לצייר (Procreate)", 2.0, Often::Some, When::Afternoon, "6"),
        Activity::new("משחקים", 1.5, Often::Most, When::Evening, "3"),
        Activity::new("ארוחת צהריים", 1.0, Often::Daily, When::At, "4"),
    ];
    acts[2].options = "שחמט, Arcade, פאזל".into();
    open(&mut r, 8, PlanSettings { days: 3, acts, ..cfg(3) });
    r.shot("look-hebrew");
    r.click("משחקים");
    r.shot("look-hebrew-card");
    // small windows
    for (w, h) in [(660.0, 470.0), (1000.0, 640.0)] {
        let mut r = Rig::new(w, h, true);
        r.app.toast = None;
        open(&mut r, 8, cfg(3));
        r.shot(&format!("look-{w}-a"));
        if w < 800.0 {
            r.click("The plan");
            r.shot(&format!("look-{w}-b"));
        }
    }
}

/// Adds the plan to the calendar, and gives the start of its first session with this title.
fn planned_at(r: &mut Rig, title: &str) -> i64 {
    r.ctrl(Key::Enter);
    r.settle();
    r.app.open_planner();
    r.settle();
    planned(r).into_iter().find(|s| s.0 == title).unwrap().2
}

/// The user's screen: the whole of a big one, with the kind of settings they have.
#[test]
#[ignore]
fn planner_looks_big() {
    let cfg = |days, max_day| PlanSettings { days, day_start: 330, day_end: 1260, max_day, acts: sample_acts(), seed: 7, ..Default::default() };
    let mut r = Rig::new(2560.0, 1400.0, true);
    r.app.toast = None;
    open(&mut r, 5, cfg(1, 360));
    r.shot("big-day");
    open(&mut r, 5, cfg(7, 360));
    r.shot("big-week");
    // the very first time
    open(&mut r, 13, PlanSettings { seed: 7, ..Default::default() });
    r.shot("big-first");
    // blocks of every height and width: nothing in them is cut off
    let mut r = Rig::new(1500.0, 980.0, false);
    r.app.toast = None;
    r.app.buckets.clear();
    let mut acts: Vec<Activity> = (1..13).map(|k| Activity::new(&format!("Sort {k} photos"), k as f64 / 12.0, Often::Daily, When::Any, "9")).collect();
    acts.iter_mut().for_each(|a| a.whole = true);
    acts.iter_mut().step_by(3).for_each(|a| a.name = "Practice the piano piece for Friday".into());
    acts.iter_mut().skip(1).step_by(3).for_each(|a| a.name = "לסדר תמונות".into());
    for days in [1, 4, 7] {
        open(&mut r, 5, PlanSettings { days, day_start: 420, day_end: 1080, max_day: 900, vary: false, brk: 10, acts: acts.clone(), limit_ok: 900, hint_done: true, ..Default::default() });
        r.shot(&format!("big-blocks-{days}"));
    }
}

/// More pictures: things in the middle of happening.
#[test]
#[ignore]
fn planner_looks_busy() {
    let cfg = |days| PlanSettings { days, day_start: 420, day_end: 1320, max_day: 540, acts: sample_acts(), hint_done: true, limit_ok: 540, seed: 7, ..Default::default() };
    let mut r = Rig::new(1500.0, 900.0, true);
    r.app.toast = None;
    open(&mut r, 6, cfg(4));
    let c = r.find("Lunch").center();
    r.drag_hold(c, c + vec2(190.0, 90.0));
    r.shot("busy-drag");
    r.release();
    r.shot("busy-kept");
    let s = r.find("Study").center();
    r.click_at(s);
    r.shot("busy-menu-week");
    r.key(Key::Escape);
    // the menu and adding in a single day
    open(&mut r, 6, cfg(1));
    let s = r.find("Study").center() + vec2(420.0, 0.0);
    r.click_at(s);
    r.shot("busy-menu-day");
    r.key(Key::Escape);
    r.click(icon::DELETE);
    r.shot("busy-cleared");
    r.click_at(pos2(1100.0, 600.0));
    r.shot("busy-add");
    r.key(Key::Escape);
    r.move_to(pos2(900.0, 500.0));
    r.frames(2);
    r.shot("busy-hover");
    // tooltips, the other clock, light
    let mut r = Rig::new(1250.0, 820.0, false);
    r.app.toast = None;
    r.app.settings.use_24h = false;
    open(&mut r, 6, cfg(7));
    let e = r.texts().into_iter().rfind(|t| t.0.contains("לשלם") || t.0.contains("…")).map(|t| t.1).unwrap();
    r.move_to(e.center());
    r.frames(45);
    r.shot("busy-tip");
    // nothing to plan
    let mut r = Rig::new(1250.0, 820.0, true);
    open(&mut r, 6, PlanSettings { acts: vec![], ..cfg(1) });
    r.shot("busy-none");
    NOW.set(today().and_hms_opt(21, 40, 0));
    r.app.planner.as_mut().unwrap().cfg.acts = sample_acts();
    r.app.planner.as_mut().unwrap().cfg.number();
    r.settle();
    r.shot("busy-late");
    // something came up at the time of a session that's in the calendar; the menu of a day
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    open(&mut r, 6, cfg(1));
    let s = planned_at(&mut r, "Study");
    event(&mut r, "Dentist", 0, s + 30, 60);
    r.settle();
    r.shot("busy-came-up");
    r.key(Key::Escape);
    r.key(Key::Escape);
    let at = r.all(&today().day().to_string()).into_iter().max_by(|a, b| a.height().total_cmp(&b.height())).unwrap();
    r.right_click_at(at.center());
    r.shot("busy-day-menu");
    r.key(Key::Escape);
    r.right_click_at(pos2(1035.0, 600.0));
    r.shot("busy-slot-menu");
    // many days, at 125% and 150%
    for (scale, days) in [(1.25, 20), (1.5, 1)] {
        let mut r = Rig::scaled(2560.0 / scale, 1400.0 / scale, scale == 1.25, scale);
        r.app.toast = None;
        open(&mut r, 6, cfg(days));
        r.shot(&format!("busy-{}", scale * 100.0));
    }
}

/// How long the frames take while something happens (at the size of a big screen).
#[test]
#[ignore]
fn planner_speed_busy() {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    let run = |r: &mut Rig, name: &str, n: usize, step: &mut dyn FnMut(&mut Rig, usize)| {
        let mut v = vec![];
        for k in 0..n {
            step(r, k);
            let t = r.frame(true);
            v.push(ms(t.ui + t.tess + t.raster));
        }
        println!("{name:<34} {:6.2} ms on average, {:6.2} at most", v.iter().sum::<f64>() / n as f64, v.iter().copied().fold(0.0, f64::max));
    };
    for days in [1, 7, 62] {
        let mut r = Rig::new(2560.0, 1400.0, true);
        r.app.toast = None;
        r.frame(true);
        println!("---- {days} days");
        NOW.set(today().and_hms_opt(5, 0, 0));
        let cfg = PlanSettings { days, day_start: 330, day_end: 1260, max_day: 360, acts: sample_acts(), seed: 7, ..Default::default() };
        r.app.planner = Some(PlanUi::new(cfg, today()));
        r.app.planner.as_mut().unwrap().cfg.number();
        run(&mut r, "opening", 14, &mut |r, k| {
            if k == 0 {
                r.app.open_planner();
            }
        });
        r.settle();
        run(&mut r, "shuffling", 40, &mut |r, k| {
            if k % 4 == 0 {
                r.push_key(Key::S);
            }
        });
        let s = r.find("Exercise").center();
        r.drag_hold(s, s + vec2(0.0, 30.0));
        run(&mut r, "dragging", 60, &mut |r, k| r.push_move(s + vec2(0.0, 30.0 + k as f32 * 4.0)));
        r.key(Key::Escape);
        r.release();
        let c = left(&r, "Exercise").center();
        r.click_at(c);
        let c = left(&r, "Exercise").center();
        r.click_at(c);
        run(&mut r, "typing a name", 30, &mut |r, k| {
            if k % 3 == 0 {
                r.push_text("a");
            }
        });
        run(&mut r, "scrolling the settings", 40, &mut |r, k| {
            if k % 4 == 0 {
                r.push_wheel(if k < 20 { -60.0 } else { 60.0 });
            }
        });
    }
}

/// Uses the window at random, and looks after every step whether the plan still makes sense.
fn monkey(seed: u64, steps: usize) {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 8) as usize % n.max(1)
    };
    crate::planner::SEED.set(Some(seed));
    let (w, h) = [(1250.0, 820.0), (1600.0, 950.0), (760.0, 600.0)][next(3)];
    let mut r = Rig::new(w, h, next(2) == 0);
    r.pace = [1.0 / 60.0, 1.0 / 20.0][seed as usize % 2];
    let days = 1 + next(9) as u32;
    // (few things to do, or a lot)
    let cfg = if next(3) == 0 { PlanSettings::default() } else { PlanSettings { day_start: 330, day_end: 1260, max_day: 480, acts: sample_acts(), ..Default::default() } };
    open(&mut r, 5 + next(8) as u32, PlanSettings { days, seed: seed + 1, ..cfg });
    let mut log: Vec<String> = vec![];
    let mut by_hand = std::collections::HashSet::new();
    let mut events = 0;
    for step in 0..steps {
        let all = r.texts();
        let spot = |next: &mut dyn FnMut(usize) -> usize| {
            if next(3) == 0 || all.is_empty() {
                pos2(30.0 + next(w as usize - 60) as f32, 40.0 + next(h as usize - 80) as f32)
            } else {
                all[all.len() - 1 - next(all.len().min(150))].1.center()
            }
        };
        let what = match next(20) {
            0..=6 => {
                let p = spot(&mut next);
                r.click_at(p);
                format!("click {p:?}")
            }
            7..=10 => {
                let (a, b) = (spot(&mut next), spot(&mut next));
                r.drag_hold(a, b);
                if next(6) == 0 {
                    r.key(Key::Escape);
                }
                r.release();
                format!("drag {a:?} to {b:?}")
            }
            11 => {
                let p = spot(&mut next);
                r.right_click_at(p);
                format!("right click {p:?}")
            }
            12..=14 => {
                let k = [Key::S, Key::Escape, Key::Delete, Key::Enter, Key::Tab, Key::Backspace, Key::ArrowDown, Key::Space][next(8)];
                r.key(k);
                format!("{k:?}")
            }
            15 => {
                let k = [Key::Z, Key::Z, Key::Y, Key::Enter, Key::A][next(5)];
                r.ctrl(k);
                format!("ctrl {k:?}")
            }
            16 => {
                let t = ["1h", "abc", "45", "שלום", "0", ","][next(6)];
                r.typing(t);
                format!("type {t}")
            }
            17 => {
                let p = spot(&mut next);
                r.move_to(p);
                r.wheel([-300.0, -80.0, 80.0, 300.0][next(4)]);
                "wheel".into()
            }
            18 => {
                events += 1;
                let (d, at, len) = (next(10) as i64, next(1440) as i64, 15 + next(180) as i64);
                event(&mut r, &format!("event {}", events % 6), d, at, len);
                format!("event on {d} at {at} for {len}")
            }
            _ => {
                let t = NOW.get().unwrap() + Duration::minutes(next(25) as i64);
                if t.date() == today() {
                    NOW.set(Some(t));
                }
                "later".into()
            }
        };
        r.frames(2);
        log.push(what);
        r.rest(&format!("seed {seed}, step {step}, after: {:#?}", &log[log.len().saturating_sub(5)..]));
        if !is_open(&r) {
            log.push("(opened again)".into());
            (r.app.modal, r.app.popup, r.app.editor, r.app.quick) = (None, None, None, None);
            r.app.open_planner();
            r.settle();
        }
        let p = planner(&r);
        let v = &p.plan.sessions;
        let bad = |why: String| -> ! {
            r.texts();
            panic!("seed {seed}, step {step}: {why}\nafter: {:#?}", &log[log.len().saturating_sub(12)..]);
        };
        let t = NOW.get().unwrap();
        for (i, s) in v.iter().enumerate() {
            if s.end <= s.start {
                bad(format!("{} has no length: {} to {}", s.title, s.start, s.end));
            }
            let Some(d) = p.day_of(s.start) else { bad(format!("{} at {} isn't on a planned day", s.title, s.start)) };
            if s.end <= t {
                bad(format!("{} is over", s.title));
            }
            // (only where somebody put it, or where it is in the calendar)
            if s.keep {
                by_hand.insert((s.start, s.end));
            }
            let there = by_hand.contains(&(s.start, s.end)) || p.old.iter().any(|e| e.start.naive_local() == s.start);
            if let Some(b) = p.busy.iter().find(|b| b.blocks && b.start < s.end && b.end > s.start).filter(|_| !there) {
                bad(format!("{} at {} is over an event: {} {} to {} (done: {}), {}, now {t}", s.title, s.start, b.title, b.start, b.end, b.done, p.about()));
            }
            let end = midnight(d) + Duration::minutes(p.cfg.end_min());
            if s.end > end && p.old.is_empty() {
                bad(format!("{} at {} is longer than its day", s.title, s.start));
            }
            if let Some(o) = v[i + 1..].iter().find(|o| o.start < s.end && o.end > s.start) {
                if p.old.is_empty() {
                    bad(format!("{} ({}) and {} ({}) overlap", s.title, s.start, o.title, o.start));
                }
            }
        }
    }
    if std::env::var_os("MONKEY_LOG").is_some() {
        println!("{log:#?}");
    }
    // undo everything and do it again: the same plan
    r.key(Key::Escape);
    if !is_open(&r) {
        r.app.open_planner();
        r.settle();
    }
    let end = plan(&r);
    let mut n = 0;
    while planner(&r).can_undo().0 && n < 100 {
        r.click_at(pos2(w / 2.0, 34.0)); // (out of any text box)
        r.ctrl(Key::Z);
        n += 1;
    }
    for _ in 0..n {
        r.ctrl(Key::Y);
    }
    assert_eq!(plan(&r), end, "seed {seed}: after {n} steps back and forth");
    crate::planner::SEED.set(None);
}

#[test]
fn used_at_random() {
    (0..12).for_each(|seed| monkey(seed, 60));
}

#[test]
#[ignore]
fn used_at_random_for_long() {
    let from = std::env::var("MONKEY").ok().and_then(|s| s.parse().ok()).unwrap_or(100);
    let n = std::env::var("MONKEYS").ok().and_then(|s| s.parse().ok()).unwrap_or(200);
    (from..from + n).for_each(|seed| monkey(seed, 150));
}
