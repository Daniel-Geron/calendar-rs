//! Which notifications an event has: any mix of the calendar's default ones, one when it starts,
//! one when it ends, and others some time before. The event editor and "Plan my days" both use
//! this.
//!
//! Google can only remind before an event starts, or right then. So the one at the end is a note
//! on the event (the private property `AT_END`), and the background helper does the reminding
//! (see `notify.rs`).

use crate::app::App;
use crate::inputs::time_box;
use crate::model::{Event, Reminder, fmt_minutes};
use crate::planner;
use crate::theme::{self, Pal, icon};
use egui::{ComboBox, DragValue, Response, RichText, Ui};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Private extended property of events that also notify when they end.
pub const AT_END: &str = "notifyAtEnd";

/// Google takes at most this many per event (the one at the end isn't among them).
pub const MOST: usize = 5;

/// ...and this many minutes before it: four weeks.
const MOST_BEFORE: i64 = 40320;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notify {
    /// The calendar's default ones.
    pub default: bool,
    /// When it starts.
    pub start: bool,
    /// When it ends.
    pub end: bool,
    /// Others, some time before.
    pub more: Vec<Reminder>,
}

fn at_start() -> Reminder {
    Reminder { method: "popup".into(), minutes: 0 }
}

impl Notify {
    /// What an event has. `defaults` are its calendar's.
    pub fn of(ev: &Event, defaults: &[Reminder]) -> Self {
        let mut n = Notify { default: ev.use_default_reminders, end: ev.notify_end, ..Default::default() };
        if n.default {
            return n;
        }
        n.more = ev.reminders.clone();
        if !ev.all_day {
            n.start = n.more.contains(&at_start());
            // Google has either the calendar's or an event's own ones. So for a mix, the calendar's
            // are copied to the event (see `reminders`): if all of them are there, it's a mix.
            n.default = defaults.iter().any(|d| *d != at_start()) && defaults.iter().all(|d| n.more.contains(d));
            n.more.retain(|r| *r != at_start() && !(n.default && defaults.contains(r)));
        }
        n
    }

    /// All of them but the one at the end, the most important ones first.
    fn list(&self, defaults: &[Reminder], all_day: bool) -> Vec<Reminder> {
        let start = (self.start && !all_day).then(at_start);
        let defaults = if self.default && !all_day { defaults } else { &[] };
        let mut v: Vec<Reminder> = vec![];
        for r in start.iter().chain(&self.more).chain(defaults) {
            if !v.contains(r) {
                v.push(r.clone());
            }
        }
        v
    }

    /// The way Google has them: "use the calendar's", or a list.
    pub fn reminders(&self, defaults: &[Reminder], all_day: bool) -> (bool, Vec<Reminder>) {
        let mut v = self.list(defaults, all_day);
        // (nothing but the calendar's: then they stay the calendar's, also if those change)
        if self.default && if all_day { v.is_empty() } else { v.iter().all(|r| defaults.contains(r)) } {
            return (true, vec![]);
        }
        v.truncate(MOST);
        v.sort_by_key(|r| std::cmp::Reverse(r.minutes));
        (false, v)
    }

    /// Google takes this many.
    fn fits(&self, defaults: &[Reminder], all_day: bool) -> bool {
        self.list(defaults, all_day).len() <= MOST
    }
}

/// The private properties this app puts on an event.
pub fn private_props(ev: &Event) -> Map<String, Value> {
    let mut m = Map::new();
    if ev.planned {
        m.insert(planner::TAG.into(), json!("1"));
    }
    if ev.notify_end {
        m.insert(AT_END.into(), json!("1"));
    }
    m
}

// ---------------------------------------------------------------------------
// In words

const UNITS: [(i64, &str); 4] = [(10080, "weeks"), (1440, "days"), (60, "hours"), (1, "minutes")];

fn split_minutes(m: i64) -> (i64, i64) {
    for (u, _) in UNITS {
        if m >= u && m % u == 0 {
            return (m / u, u);
        }
    }
    (m, 1)
}

/// For an all-day event: how many days before it, and at which minute of that day.
fn split_days(m: i64) -> (i64, i64) {
    let days = (m + 1439).div_euclid(1440);
    (days, days * 1440 - m)
}

/// "10 minutes before", "at start", "1 day before at 09:00" (for an all-day event)
fn how_long(r: &Reminder, all_day: bool, h24: bool) -> String {
    let (days, at) = split_days(r.minutes);
    let (n, u) = split_minutes(if all_day { days * 1440 } else { r.minutes });
    let unit = UNITS.iter().find(|x| x.0 == u).map_or("minutes", |x| x.1);
    let unit = if n == 1 { unit.trim_end_matches('s') } else { unit };
    let at = if all_day { format!(" at {}", fmt_minutes(at as u32, h24)) } else { String::new() };
    match (n, all_day) {
        (0, true) => format!("on the day{at}"),
        (0, false) => "at start".into(),
        _ => format!("{n} {unit} before{at}"),
    }
}

pub fn describe_reminder(r: &Reminder, all_day: bool, h24: bool) -> String {
    format!("{} {}", if r.method == "email" { "Email" } else { "Notification" }, how_long(r, all_day, h24))
}

// ---------------------------------------------------------------------------
// The controls

pub struct Look<'a> {
    pub pal: Pal,
    /// The calendar's default ones.
    pub defaults: &'a [Reminder],
    pub all_day: bool,
    /// It's about several events ("When each starts"), in a narrow column.
    pub each: bool,
    /// Every event notifies when it starts, or when it ends, anyway (in the settings).
    pub every: (bool, bool),
    /// Desktop notifications are on.
    pub on: bool,
    pub h24: bool,
}

impl App {
    /// A calendar's default notifications (for events that aren't all-day).
    pub fn default_reminders(&self, cal: &str) -> &[Reminder] {
        self.cal(cal).map_or(&[], |c| &c.default_reminders)
    }

    pub fn notify_look(&self, cal: &str, all_day: bool, each: bool) -> Look<'_> {
        let s = &self.settings;
        Look { pal: self.pal, defaults: self.default_reminders(cal), all_day, each, every: (s.notify_every_start, s.notify_every_end), on: s.notifications, h24: s.use_24h }
    }
}

/// The checkboxes, and a line for each other one.
pub fn notify_ui(ui: &mut Ui, n: &mut Notify, l: &Look) {
    let pal = l.pal;
    // (all-day events have other default ones, and Google doesn't tell which)
    let what = match l.defaults {
        _ if l.all_day => String::new(),
        [] => " (none)".into(),
        v => {
            let v: Vec<String> = v.iter().map(|r| format!("{}{}", if r.method == "email" { "email " } else { "" }, how_long(r, false, l.h24))).collect();
            format!(": {}", v.join(", "))
        }
    };
    let now = n.clone();
    // a checkbox that can't be switched on when there are too many already
    let check = |ui: &mut Ui, on: &mut bool, with: Notify, text: String| -> Response {
        let ok = *on || with.fits(l.defaults, l.all_day);
        ui.add_enabled_ui(ok, |ui| theme::check(ui, on, text)).inner.on_disabled_hover_text(format!("Google allows {MOST} notifications for an event"))
    };
    let r = check(ui, &mut n.default, Notify { default: true, ..now.clone() }, format!("Calendar default{what}"));
    if r.changed() && l.all_day && n.default {
        n.more.clear(); // (it's one or the other, see `what`)
    }
    let word = if l.each { "each" } else { "it" };
    let start_end = |ui: &mut Ui, n: &mut Notify| {
        if l.all_day {
            return;
        }
        check(ui, &mut n.start, Notify { start: true, ..now.clone() }, format!("When {word} starts"));
        theme::check(ui, &mut n.end, format!("When {word} ends")).on_hover_text("Only on this PC. Google has no notifications for the end of an event, so your phone won't show it");
    };
    let more = |ui: &mut Ui, n: &mut Notify| {
        // one that isn't there yet
        let have = Notify { default: n.default && !l.all_day, ..n.clone() }.list(l.defaults, l.all_day);
        // (for a whole day: in the morning of the day before, two days before, a week before...)
        let times: &[i64] = if l.all_day { &[900, 2340, 9540, 420, 3780] } else { &[10, 30, 60, 5, 15, 120] };
        let new = times.iter().map(|m| Reminder { method: "popup".into(), minutes: *m }).find(|r| !have.contains(r));
        if let Some(r) = new.filter(|_| have.len() < MOST) {
            if ui.small_button("Add another").on_hover_text("Some other time before").clicked() {
                n.more.push(r);
                n.default &= !l.all_day;
            }
        }
    };
    if l.each {
        start_end(ui, n);
    } else {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            start_end(ui, n);
            more(ui, n);
        });
    }
    reminder_rows(ui, &mut n.more, !l.each, l.all_day, l.h24);
    if l.each {
        more(ui, n);
    }
    let note = |ui: &mut Ui, t: &str| ui.label(RichText::new(t).size(12.0).color(pal.dim));
    if n.end && !l.all_day && !l.on {
        note(ui, "Desktop notifications are off in Settings, so the one at the end won't come.");
    } else if !l.all_day && l.on {
        match l.every {
            (true, true) => _ = note(ui, "Settings: every event also notifies when it starts and when it ends."),
            (true, false) => _ = note(ui, "Settings: every event also notifies when it starts."),
            (false, true) => _ = note(ui, "Settings: every event also notifies when it ends."),
            _ => {}
        }
    }
}

/// A line for each reminder, to change or remove it. `kinds`: email or notification can be chosen.
pub fn reminder_rows(ui: &mut Ui, list: &mut Vec<Reminder>, kinds: bool, all_day: bool, h24: bool) {
    let mut remove = None;
    for (i, r) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if kinds {
                ComboBox::from_id_salt(("rem_m", i)).selected_text(if r.method == "email" { "Email" } else { "Notification" }).width(110.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut r.method, "popup".to_string(), "Notification");
                    ui.selectable_value(&mut r.method, "email".to_string(), "Email");
                });
            }
            let (days, at) = split_days(r.minutes);
            let (mut k, mut u) = split_minutes(if all_day { days * 1440 } else { r.minutes });
            let (before, mut time) = ((k, u), at as u32);
            let units = if all_day { &UNITS[..2] } else { &UNITS[..] };
            u = u.max(units[units.len() - 1].0);
            let least = (all_day && days > 0) as i64;
            ui.add(DragValue::new(&mut k).range(least..=MOST_BEFORE / u).speed(0.2));
            ComboBox::from_id_salt(("rem_u", i)).selected_text(units.iter().find(|x| x.0 == u).map_or("minutes", |x| x.1)).width(90.0).show_ui(ui, |ui| {
                for (val, name) in units.iter().rev() {
                    ui.selectable_value(&mut u, *val, *name);
                }
            });
            ui.label(if all_day { "before at" } else { "before" });
            if all_day {
                time_box(ui, &format!("rem_t{i}"), &mut time, None, h24);
            }
            if (k, u) != before || time != at as u32 {
                // (Google has nothing for later on the day itself)
                let k = if time > 0 { k.max(all_day as i64) } else { k };
                r.minutes = (k * u - if all_day { time as i64 } else { 0 }).clamp(0, MOST_BEFORE);
            }
            if crate::app::small_icon(ui, icon::CLOSE, "Remove notification").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(minutes: i64) -> Reminder {
        Reminder { method: "popup".into(), minutes }
    }
    fn mail(minutes: i64) -> Reminder {
        Reminder { method: "email".into(), minutes }
    }
    /// An event the way Google has it.
    fn saved(n: &Notify, defaults: &[Reminder], all_day: bool) -> Event {
        let (use_default_reminders, reminders) = n.reminders(defaults, all_day);
        Event { use_default_reminders, reminders, notify_end: n.end, all_day, ..Default::default() }
    }

    #[test]
    fn every_mix_survives_saving() {
        for defaults in [vec![], vec![r(10)], vec![r(30), mail(1440)], vec![r(0)], vec![r(10), r(0)]] {
            for bits in 0..16 {
                let n = Notify { default: bits & 1 > 0, start: bits & 2 > 0, end: bits & 4 > 0, more: if bits & 8 > 0 { vec![r(60)] } else { vec![] } };
                let ev = saved(&n, &defaults, false);
                assert!(!ev.use_default_reminders || ev.reminders.is_empty());
                // what goes off is what was asked for...
                let goes_off = |ev: &Event| {
                    let mut v = if ev.use_default_reminders { defaults.clone() } else { ev.reminders.clone() };
                    v.sort_by_key(|r| (r.minutes, r.method.clone()));
                    v
                };
                let mut want: Vec<Reminder> = if n.default { defaults.clone() } else { vec![] };
                want.extend(n.start.then(|| r(0)).into_iter().chain(n.more.clone()));
                want.sort_by_key(|r| (r.minutes, r.method.clone()));
                want.dedup();
                assert_eq!(goes_off(&ev), want, "{n:?} with {defaults:?}");
                // ...also after it was opened and saved again
                let again = saved(&Notify::of(&ev, &defaults), &defaults, false);
                assert_eq!((goes_off(&again), again.notify_end), (want, n.end), "{n:?} with {defaults:?}");
                // and it's shown the way it was chosen (if there's only one way to say it)
                if !defaults.is_empty() && !defaults.contains(&r(0)) {
                    assert_eq!(Notify::of(&ev, &defaults), n);
                }
            }
        }
    }

    #[test]
    fn the_calendars_own_stay_the_calendars() {
        let n = Notify { default: true, end: true, ..Default::default() };
        assert_eq!(n.reminders(&[r(10)], false), (true, vec![]));
        assert_eq!(n.reminders(&[], false), (true, vec![]));
        // a mix is a copy of them, the earliest first
        let n = Notify { default: true, start: true, more: vec![r(60)], ..Default::default() };
        assert_eq!(n.reminders(&[r(10)], false), (false, vec![r(60), r(10), r(0)]));
        // nothing at all
        assert_eq!(Notify::default().reminders(&[r(10)], false), (false, vec![]));
    }

    #[test]
    fn no_more_than_google_takes() {
        let defaults = [r(10), r(20), r(30), r(40)];
        let n = Notify { default: true, start: true, more: vec![r(60), r(90)], ..Default::default() };
        assert!(!n.fits(&defaults, false));
        let (_, v) = n.reminders(&defaults, false);
        assert_eq!(v.len(), 5);
        assert!([r(0), r(60), r(90)].iter().all(|x| v.contains(x)), "the calendar's are the first to go: {v:?}");
    }

    #[test]
    fn all_day_events() {
        // there's no "when it starts" for those, and no mixing with the calendar's
        let n = Notify { default: true, start: true, end: true, more: vec![] };
        assert_eq!(n.reminders(&[r(10)], true), (true, vec![]));
        let n = Notify { default: false, more: vec![r(1440), r(0)], ..Default::default() };
        let ev = saved(&n, &[r(10)], true);
        assert_eq!(ev.reminders, [r(1440), r(0)]);
        assert_eq!(Notify::of(&ev, &[r(10)]), n);
    }

    #[test]
    fn in_words() {
        assert_eq!([r(0), r(1), r(60), r(90), mail(1440)].map(|x| describe_reminder(&x, false, true)), ["Notification at start", "Notification 1 minute before", "Notification 1 hour before", "Notification 90 minutes before", "Email 1 day before"]);
        // for a whole day it's a day and a time, not "15 hours before"
        let said = [r(0), r(30), r(420), r(900), mail(1440), r(2340), r(9540), r(20160)].map(|x| describe_reminder(&x, true, true));
        let want = ["on the day at 00:00", "1 day before at 23:30", "1 day before at 17:00", "1 day before at 09:00", "1 day before at 00:00", "2 days before at 09:00", "1 week before at 09:00", "2 weeks before at 00:00"];
        assert_eq!(said.each_ref().map(|s| s.split_once(' ').unwrap().1), want);
        assert_eq!(describe_reminder(&r(420), true, false), "Notification 1 day before at 5pm");
    }
}
