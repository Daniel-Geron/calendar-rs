//! Puts a finished plan into the calendar, and takes it out again ("Undo"). The calendar on
//! screen changes right away; Google gets the changes in the background, a few at a time. If
//! that fails, everything is put back the way it was.

use crate::api::{Api, NO_CONNECTION, is_busy, reminders_json, status_of, time_json};
use crate::app::{App, Msg, Undo};
use crate::auth;
use crate::model::*;
use crate::planner::Session;
use crate::planui::{PlanUi, to_local};
use crate::remind::{Notify, private_props};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const NOTE: &str = "Planned with the day planner";

/// What went wrong, and whether everything is back the way it was.
pub type Failed = (String, bool);

/// What this needs from Google Calendar (tests use a pretend one).
trait Store: Sync {
    fn add(&self, cal: &str, body: &Value) -> Result<(), String>;
    fn remove(&self, cal: &str, id: &str) -> Result<(), String>;
    fn bring_back(&self, ev: &Event) -> Result<(), String>;
    fn pause(&self, seconds: f32) {
        pause(seconds);
    }
}

/// Waits (in tests not that long).
pub fn pause(seconds: f32) {
    std::thread::sleep(Duration::from_secs_f32(if cfg!(test) { seconds / 100.0 } else { seconds }));
}

impl Store for Api {
    fn add(&self, cal: &str, body: &Value) -> Result<(), String> {
        match self.insert(cal, body) {
            // it arrived the first time (events get their id here, so none is added twice)
            Err(e) if status_of(&e) == 409 => Ok(()),
            r => r.map(|_| ()),
        }
    }
    fn remove(&self, cal: &str, id: &str) -> Result<(), String> {
        self.delete(cal, id)
    }
    fn bring_back(&self, ev: &Event) -> Result<(), String> {
        self.restore(ev).map(|_| ())
    }
}

/// How often it's worth trying again after this error (more often than `Api` did already): Google
/// limits how much can be changed at once, and connections hiccup.
fn retries(e: &str) -> usize {
    match status_of(e) {
        s @ (403 | 429) if is_busy(s, e) => 5,
        s if is_busy(s, e) => 1,
        _ if e.starts_with(NO_CONNECTION) => 2,
        _ => 0,
    }
}

/// Does `f`, again if that may help. `pause` waits a number of seconds.
pub fn retrying<T>(pause: &dyn Fn(f32), f: impl Fn() -> Result<T, String>) -> Result<T, String> {
    let mut n = 0;
    loop {
        match f() {
            Err(e) if n < retries(&e) => {
                pause((1u32 << n).min(32) as f32);
                n += 1;
            }
            r => return r,
        }
    }
}

fn patiently(s: &impl Store, f: impl Fn() -> Result<(), String>) -> Result<(), String> {
    retrying(&|seconds| s.pause(seconds), f)
}

/// Does `f` for everything in `list`, four at a time, until one fails. Returns what was started
/// (it may have arrived even if it failed), and the first error.
pub fn each<T: Sync>(list: &[T], f: impl Fn(&T) -> Result<(), String> + Sync) -> (Vec<usize>, Option<String>) {
    let (next, stop, error) = (AtomicUsize::new(0), AtomicBool::new(false), Mutex::new(None));
    std::thread::scope(|scope| {
        for _ in 0..list.len().min(4) {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(x) = list.get(i) else { return };
                    if let Err(e) = f(x) {
                        stop.store(true, Ordering::Relaxed);
                        error.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                    }
                }
            });
        }
    });
    let started = next.into_inner().min(list.len());
    ((0..started).collect(), error.into_inner().unwrap_or_else(|e| e.into_inner()))
}

/// Tries to do `f` for everything in `list`, even if some of it fails. True if all of it worked.
fn all<T: Sync>(list: &[T], f: impl Fn(&T) -> Result<(), String> + Sync) -> bool {
    let bad = AtomicUsize::new(0);
    each(list, |x| {
        // (no use trying hundreds of times without a connection)
        if bad.load(Ordering::Relaxed) < 8 && f(x).is_err() {
            bad.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    });
    bad.into_inner() == 0
}

fn id_of(body: &Value) -> &str {
    body["id"].as_str().unwrap_or_default()
}

/// Adds the new events, and only then removes the old ones.
fn swap(s: &impl Store, cal: &str, add: &[Value], remove: &[Event]) -> Result<(), Failed> {
    let (started, error) = each(add, |b| patiently(s, || s.add(cal, b)));
    if let Some(e) = error {
        let clean = all(&started, |i| patiently(s, || s.remove(cal, id_of(&add[*i]))));
        return Err((e, clean));
    }
    let (started, error) = each(remove, |e| patiently(s, || s.remove(cal, &e.id)));
    if let Some(e) = error {
        let old = all(&started, |i| patiently(s, || s.bring_back(&remove[*i])));
        let new = all(add, |b| patiently(s, || s.remove(cal, id_of(b))));
        return Err((e, old && new));
    }
    Ok(())
}

/// The other way around: brings the old ones back, then removes what was added.
fn swap_back(s: &impl Store, cal: &str, added: &[String], removed: &[Event]) -> Result<(), Failed> {
    let back = each(removed, |e| patiently(s, || s.bring_back(e))).1;
    let gone = each(added, |id| patiently(s, || s.remove(cal, id))).1;
    match back.or(gone) {
        Some(e) => Err((e, false)),
        None => Ok(()),
    }
}

/// Whatever happens in there, there is an answer (or the window would wait for it forever).
fn answer(f: impl FnOnce() -> Result<(), Failed>) -> Result<(), Failed> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(("Something went wrong".into(), false)))
}

fn new_id() -> String {
    format!("plan{}", crate::edits::new_id())
}

/// The event for a session. `defaults` are the calendar's notifications.
fn event_of(s: &Session, cal: &str, notify: &Notify, defaults: &[Reminder]) -> Event {
    let (use_default_reminders, reminders) = notify.reminders(defaults, false);
    Event {
        id: new_id(),
        cal_id: cal.into(),
        title: s.title.clone(),
        description: NOTE.into(),
        color_id: Some(s.color.clone()).filter(|c| event_color(c).is_some()),
        start: to_local(s.start),
        end: to_local(s.end),
        use_default_reminders,
        reminders,
        notify_end: notify.end,
        visibility: "default".into(),
        self_organizer: true,
        guests_can_invite: true,
        guests_can_see: true,
        planned: true,
        ..Default::default()
    }
}

fn body_of(e: &Event) -> Value {
    let mut b = json!({
        "id": e.id,
        "summary": e.title,
        "description": e.description,
        "start": time_json(false, &e.start),
        "end": time_json(false, &e.end),
        "reminders": reminders_json(e.use_default_reminders, &e.reminders),
        "extendedProperties": { "private": private_props(e) },
    });
    if let Some(c) = &e.color_id {
        b["colorId"] = json!(c);
    }
    b
}

impl PlanUi {
    /// What adding the plan would change: sessions that aren't in the calendar yet, and events
    /// planned before that aren't in this plan.
    pub fn changes(&self) -> (Vec<&Session>, Vec<&Event>) {
        let mut old: HashMap<NaiveDateTime, Vec<&Event>> = HashMap::new();
        for e in &self.old {
            old.entry(e.start.naive_local()).or_default().push(e);
        }
        // other notifications mean new events
        let notify = &self.cfg.notify;
        let as_before = self.cfg.notified.as_ref().is_none_or(|n| n == notify);
        let same = |s: &Session, e: &Event| {
            as_before && e.notify_end == notify.end && e.end.naive_local() == s.end && e.title.trim() == s.title.trim() && e.color_id.as_deref().unwrap_or("") == s.color
        };
        let add = self
            .plan
            .sessions
            .iter()
            .filter(|s| {
                let Some(v) = old.get_mut(&s.start) else { return true };
                match v.iter().position(|e| same(s, e)) {
                    Some(i) => {
                        v.remove(i);
                        false
                    }
                    None => true,
                }
            })
            .collect();
        (add, old.into_values().flatten().collect())
    }
}

fn events(n: usize) -> String {
    if n == 1 { "1 event".into() } else { format!("{n} events") }
}

impl App {
    /// Puts the plan into the calendar.
    pub fn add_plan(&mut self, p: &mut PlanUi) {
        let Some(cal) = self.plan_target(p) else { return };
        let (add, remove) = p.changes();
        let new: Vec<Event> = add.into_iter().map(|s| event_of(s, &cal, &p.cfg.notify, self.default_reminders(&cal))).collect();
        let old: Vec<Event> = remove.into_iter().cloned().collect();
        if new.is_empty() && old.is_empty() {
            return;
        }
        let first = new.iter().chain(&old).map(|e| e.start_date()).min().unwrap_or(p.from);
        old.iter().for_each(|e| self.remove_local(&e.key()));
        new.iter().for_each(|e| self.insert_local(e.clone()));
        if self.cal(&cal).is_some_and(|c| !self.cal_visible(c)) {
            // or it would look like nothing happened
            self.settings.cal_visible.insert(cal.clone(), true);
            self.save_settings();
        }
        p.added();
        self.popup = None;
        self.go_to(first);
        self.forget_undo();
        let ids: Vec<String> = new.iter().map(|e| e.id.clone()).collect();
        if self.demo {
            self.plan_saved(cal, ids, old);
            return;
        }
        let bodies: Vec<Value> = new.iter().map(body_of).collect();
        self.notify_busy(match (new.len(), old.len()) {
            (0, n) => format!("Removing {}…", events(n)),
            (n, 0) => format!("Adding {}…", events(n)),
            _ => "Updating your calendar…".into(),
        });
        self.plan_cal = Some(cal.clone());
        self.change(vec![cal.clone()], move |api| {
            let result = answer(|| swap(api, &cal, &bodies, &old));
            Msg::PlanAdded { cal: cal.clone(), added: ids.clone(), removed: old.clone(), result }
        });
    }

    fn plan_saved(&mut self, cal: String, added: Vec<String>, removed: Vec<Event>) {
        let msg = match (added.len(), removed.len()) {
            (0, n) => format!("Removed {}", events(n)),
            (n, 0) => format!("Added {}", events(n)),
            (n, m) => format!("Added {} and removed {m} from the plan before", events(n)),
        };
        self.notify_undo(&msg, Undo::Plan { cal, added, removed });
    }

    pub fn on_plan_added(&mut self, cal: String, added: Vec<String>, removed: Vec<Event>, r: Result<(), Failed>) {
        self.plan_done();
        match r {
            Ok(()) => self.plan_saved(cal, added, removed),
            Err((e, clean)) => {
                added.iter().for_each(|id| self.remove_local(&(cal.clone(), id.clone())));
                removed.into_iter().for_each(|ev| self.insert_local(ev));
                if let Some(p) = &mut self.planner {
                    p.not_added();
                }
                let end = if clean { "Your calendar is as it was, and the plan is still in \"Plan my days\"." } else { "Some of it may be in your calendar. Try again from \"Plan my days\"." };
                self.plan_failed("Couldn't add the plan", e, end);
            }
        }
    }

    /// Undo "Add to calendar": brings back what it replaced and removes what it added.
    pub fn undo_plan(&mut self, cal: String, added: Vec<String>, removed: Vec<Event>) {
        added.iter().for_each(|id| self.remove_local(&(cal.clone(), id.clone())));
        removed.iter().for_each(|e| self.insert_local(e.clone()));
        self.notify(if removed.is_empty() { "Plan removed".into() } else { "Your earlier plan is back".into() });
        if let Some(p) = &mut self.planner {
            p.not_added();
        }
        if self.demo {
            return;
        }
        self.plan_cal = Some(cal.clone());
        self.change(vec![cal.clone()], move |api| {
            let result = answer(|| swap_back(api, &cal, &added, &removed));
            Msg::PlanUndone { result }
        });
    }

    pub fn on_plan_undone(&mut self, r: Result<(), Failed>) {
        self.plan_done();
        if let Err((e, _)) = r {
            self.plan_failed("Couldn't undo all of it", e, "Look for leftover events in your calendar.");
        }
    }

    /// Google has (or hasn't) got it. (What's really there now is read again anyway.)
    fn plan_done(&mut self) {
        self.plan_cal = None;
        if self.settings.notifications && !self.demo {
            crate::notify::poke_agent();
        }
    }

    fn plan_failed(&mut self, what: &str, e: String, end: &str) {
        self.unsaved = true;
        if e == auth::REAUTH {
            return self.save_failed(e); // signed out
        }
        if e.starts_with(NO_CONNECTION) {
            self.offline = true;
            self.notify(format!("{what}: no internet connection. {end}"));
        } else {
            self.notify(format!("{what}: {e}. {end}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A pretend calendar. `plan` says what each call answers.
    struct Fake {
        have: Mutex<BTreeSet<String>>,
        calls: AtomicUsize,
        waited: Mutex<f32>,
        answer: Box<dyn Fn(usize, &str) -> Result<(), String> + Sync>,
    }

    impl Fake {
        fn new(have: &[&str], answer: impl Fn(usize, &str) -> Result<(), String> + Sync + 'static) -> Self {
            Fake { have: Mutex::new(have.iter().map(|s| s.to_string()).collect()), calls: AtomicUsize::new(0), waited: Mutex::new(0.0), answer: Box::new(answer) }
        }
        fn call(&self, what: String) -> Result<(), String> {
            (self.answer)(self.calls.fetch_add(1, Ordering::SeqCst), &what)
        }
        fn now(&self) -> Vec<String> {
            self.have.lock().unwrap().iter().cloned().collect()
        }
    }

    impl Store for Fake {
        fn add(&self, _: &str, body: &Value) -> Result<(), String> {
            self.call(format!("add {}", id_of(body)))?;
            assert!(self.have.lock().unwrap().insert(id_of(body).into()), "added twice");
            Ok(())
        }
        fn remove(&self, _: &str, id: &str) -> Result<(), String> {
            self.call(format!("remove {id}"))?;
            self.have.lock().unwrap().remove(id);
            Ok(())
        }
        fn bring_back(&self, ev: &Event) -> Result<(), String> {
            self.call(format!("back {}", ev.id))?;
            self.have.lock().unwrap().insert(ev.id.clone());
            Ok(())
        }
        fn pause(&self, seconds: f32) {
            *self.waited.lock().unwrap() += seconds;
        }
    }

    fn news(n: usize) -> Vec<Value> {
        (0..n).map(|i| json!({ "id": format!("new{i:03}") })).collect()
    }
    fn olds(ids: &[&str]) -> Vec<Event> {
        ids.iter().map(|id| Event { id: id.to_string(), ..Default::default() }).collect()
    }

    #[test]
    fn swaps_the_plans() {
        let f = Fake::new(&["a", "b", "mine"], |_, _| Ok(()));
        assert!(swap(&f, "c", &news(30), &olds(&["a", "b"])).is_ok());
        assert_eq!(f.now().len(), 31);
        assert!(f.now().contains(&"mine".to_string()) && !f.now().contains(&"a".to_string()));
        // and back again
        let ids: Vec<String> = news(30).iter().map(|b| id_of(b).to_string()).collect();
        assert!(swap_back(&f, "c", &ids, &olds(&["a", "b"])).is_ok());
        assert_eq!(f.now(), ["a", "b", "mine"]);
    }

    #[test]
    fn waits_when_google_is_busy() {
        let limit = "Google Calendar error 403: Rate Limit Exceeded";
        let f = Fake::new(&[], move |n, _| if n % 3 == 0 { Err(limit.into()) } else { Ok(()) });
        assert!(swap(&f, "c", &news(50), &[]).is_ok());
        assert_eq!(f.now().len(), 50);
        assert!(*f.waited.lock().unwrap() > 0.0);
        assert_eq!(["Google Calendar error 429: Too many", "Google Calendar error 503: Backend Error", "Network error: dns", "Google Calendar error 403: Forbidden", "Google Calendar error 400: Bad Request"].map(retries), [5, 1, 2, 0, 0]);
    }

    #[test]
    fn puts_everything_back_when_adding_fails() {
        for bad in ["add new007", "add new000", "remove b", "remove a"] {
            let f = Fake::new(&["a", "b", "mine"], move |_, what| if what == bad { Err("Google Calendar error 400: no".into()) } else { Ok(()) });
            let r = swap(&f, "c", &news(20), &olds(&["a", "b"]));
            assert_eq!(r, Err(("Google Calendar error 400: no".into(), true)), "{bad}");
            assert_eq!(f.now(), ["a", "b", "mine"], "{bad}");
        }
    }

    #[test]
    fn says_so_when_the_connection_is_gone_for_good() {
        // it breaks off in the middle and doesn't come back
        let f = Fake::new(&["a", "mine"], |n, _| if n >= 10 { Err("Network error: timed out".into()) } else { Ok(()) });
        let r = swap(&f, "c", &news(200), &olds(&["a"]));
        assert_eq!(r, Err(("Network error: timed out".into(), false)));
        assert!(f.now().contains(&"a".to_string()), "the old plan must not be lost");
        assert!(f.calls.load(Ordering::SeqCst) < 100, "gives up soon");
    }

    #[test]
    fn ids_google_accepts() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert!((5..=1024).contains(&a.len()) && a.chars().all(|c| c.is_ascii_digit() || ('a'..='v').contains(&c)), "{a}");
    }
}
