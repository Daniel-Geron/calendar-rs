//! Tests: tasks, the way they're used. What the app asks of Google Tasks is done by a pretend one.
use crate::edits::Scope;
use crate::edittest::{Dice, seeds};
use crate::model::*;
use crate::recur::presets;
use crate::tasks::{Ask, GTask, SchedTask, TASKS_CAL, TaskList, TaskMeta, series_key};
use crate::taskui::{DONE, TaskRef, task_ref};
use crate::uitest::Rig;
use chrono::{Datelike, Duration, NaiveDate};
use egui::Key;
use std::collections::HashSet;

/// The app and what's in Google Tasks.
struct Lists {
    r: Rig,
    there: Vec<GTask>,
}

fn today() -> NaiveDate {
    right_now().date_naive()
}

fn task(id: &str, title: &str, due: Option<i64>) -> GTask {
    GTask { id: id.into(), list: "l1".into(), title: title.into(), due: due.map(|n| today() + Duration::days(n)), ..Default::default() }
}

fn waiting(id: &str, title: &str, day: i64, minute: Option<u32>, rule: Option<&str>) -> SchedTask {
    SchedTask { id: id.into(), list: "l1".into(), title: title.into(), date: today() + Duration::days(day), minute, rrule: rule.map(Into::into), ..Default::default() }
}

/// What can be seen of a task, wherever it is.
fn seen(t: &GTask) -> String {
    format!("{} in {} {:?} {:?}{}", t.title, t.list, t.due, t.notes, if t.done { " done" } else { "" })
}

impl Lists {
    fn new(w: f32, h: f32, google: Vec<GTask>, here: Vec<SchedTask>) -> Lists {
        let mut r = Rig::new(w, h, true);
        r.app.toast = None;
        r.app.buckets.values_mut().for_each(|v| v.clear());
        r.app.task_lists = [("l1", "My Tasks"), ("l2", "Shopping")].map(|(id, title)| TaskList { id: id.into(), title: title.into() }).to_vec();
        r.app.settings.hour_height = 32.0;
        (r.app.gtasks, r.app.schedule) = (google.clone(), here);
        r.app.task_meta.clear();
        r.app.rebuild_tasks();
        r.settle();
        Lists { r, there: google }
    }

    /// Does what was asked, the way Google does it. Then it has what's on screen.
    #[track_caller]
    fn same(&mut self, about: &str) {
        for a in std::mem::take(&mut self.r.app.asked) {
            let find = |v: &[GTask], list: &str, id: &str| v.iter().position(|t| t.id == id && t.list == list).unwrap_or_else(|| panic!("{about}: {id} isn't there: {a:?}"));
            match &a {
                // (a new one is never done yet)
                Ask::Add(t) => self.there.push(GTask { done: false, link: None, ..t.clone() }),
                Ask::Patch { list, id, body } => {
                    let i = find(&self.there, list, id);
                    let t = &mut self.there[i];
                    for (k, v) in body.as_object().unwrap() {
                        match k.as_str() {
                            "title" => t.title = v.as_str().unwrap().into(),
                            "notes" => t.notes = v.as_str().unwrap().into(),
                            "due" => t.due = v.as_str().map(|s| s[..10].parse().unwrap()),
                            "status" => t.done = v == "completed",
                            "completed" => assert!(v.is_null()),
                            _ => panic!("{about}: {a:?}"),
                        }
                    }
                }
                Ask::Delete { list, id } => _ = self.there.remove(find(&self.there, list, id)),
            }
        }
        let sorted = |v: &[GTask]| {
            let mut v: Vec<String> = v.iter().map(|t| format!("{} {}", t.id, seen(t))).collect();
            v.sort();
            v
        };
        assert_eq!(sorted(&self.r.app.gtasks), sorted(&self.there), "{about}");
        // nothing old is left in the views
        let shown = self.shown();
        self.r.app.rebuild_tasks();
        assert_eq!(shown, self.shown(), "{about}");
    }

    /// Everything about tasks that's on screen: in the days around today, and those without a date.
    fn shown(&self) -> Vec<String> {
        let mut known = HashSet::new();
        let app = &self.r.app;
        let days = app.buckets.iter().filter(|(k, _)| k.0 == TASKS_CAL).flat_map(|(_, v)| v).filter(|e| known.insert(e.id.clone()));
        let mut v: Vec<String> = days.map(|e| format!("{} {} {:?} {:?} {}", e.start.format("%Y-%m-%d %H:%M"), e.title, e.all_day, e.description, e.event_type)).collect();
        v.extend(app.gtasks.iter().filter(|t| t.due.is_none()).map(seen));
        v.sort();
        v
    }

    fn said(&self) -> String {
        self.r.app.toast.as_ref().map(|t| t.msg.clone()).unwrap_or_default()
    }

    /// Those still waiting here, with their next days (0 = today).
    fn here(&self) -> Vec<(String, Vec<i64>)> {
        let days = |t: &SchedTask| t.pending_between(today() - Duration::days(60), today() + Duration::days(20)).iter().map(|d| (*d - today()).num_days()).collect();
        self.r.app.schedule.iter().map(|t| (t.title.clone(), days(t))).collect()
    }

    /// Does something. Says what.
    fn act(&mut self, d: &mut Dice) -> String {
        let app = &mut self.r.app;
        let mut known = HashSet::new();
        let near = |e: &&Event| (e.start_date() - today()).num_days().abs() < 25;
        let mut list: Vec<Event> = app.buckets.iter().filter(|(k, _)| k.0 == TASKS_CAL).flat_map(|(_, v)| v).filter(near).filter(|e| known.insert(e.id.clone())).cloned().collect();
        list.extend(app.gtasks.iter().filter(|t| t.due.is_none()).map(|t| Event { id: format!("t|{}|{}", t.list, t.id), cal_id: TASKS_CAL.into(), title: t.title.clone(), ..Default::default() }));
        list.sort_by_key(|e| (e.start, e.title.clone(), e.id.clone()));
        let ev = if list.is_empty() { None } else { Some(d.one(&list)) };
        let of = |e: &Event| format!("{} {} ({})", e.title, e.start.format("%m-%d %H:%M"), &e.id[..1]);
        let time = |ed: &crate::editor::Editor| (!ed.all_day).then_some(ed.sm);
        let rule = |ed: &crate::editor::Editor| ed.rule.as_ref().map(|r| r.to_rrule(true));
        let what = match (&ev, d.below(12)) {
            (None, _) | (_, 0 | 1) => {
                let now = local_at(today() + Duration::days(d.below(20) - 4), 30 * d.below(48));
                let mut ed = app.blank_editor("work".into(), now, now, true);
                ed.task = true;
                ed.task_list = "l1".into();
                ed.title = d.one(&["Shop", "Call", "לקנות חלב"]).into();
                random_task(d, &mut ed);
                assert!(app.save_editor(&mut ed), "{:?}", ed.error);
                format!("new {} {} {:?} undated {} {:?}", ed.title, ed.sd, time(&ed), ed.undated, rule(&ed))
            }
            (Some(e), 2..=4) => {
                app.open_task_editor(e, d.often(15), d.often(15));
                let mut ed = app.editor.take().unwrap();
                random_task(d, &mut ed);
                assert!(app.save_editor(&mut ed), "{:?}", ed.error);
                format!("edit {} to {} {} {:?} undated {} hide {} {:?} {}", of(e), ed.title, ed.sd, time(&ed), ed.undated, ed.task_hide, rule(&ed), ed.task_list)
            }
            (Some(e), 5 | 6) if !e.id.starts_with("r|") && e.start.year() > 2000 => {
                let day = e.start_date() + Duration::days(d.below(9) - 4);
                let all_day = if d.often(20) { !e.all_day } else { e.all_day };
                let minute = if d.often(50) { minute_of_day(&e.start) as i64 } else { 15 * d.below(96) };
                let s = if all_day { local_midnight(day) } else { local_at(day, minute) };
                app.request_reschedule(e.key(), s, s + Duration::minutes(30), all_day);
                format!("drag {} to {s} all day {all_day}", of(e))
            }
            (Some(e), 7) => {
                app.request_delete(e.key());
                format!("delete {}", of(e))
            }
            (Some(e), 8 | 9) => {
                let late = e.start_date() < today() && e.start.year() > 2000;
                let text = match task_ref(&e.id).unwrap() {
                    TaskRef::Sched { id, date } => {
                        let add = d.often(50) || app.sched(&id).unwrap().rrule.is_none();
                        app.take_one(&id, date, add);
                        if add { "add now" } else { "skip" }
                    }
                    TaskRef::Google { id, .. } if late && e.event_type != DONE && d.often(50) => {
                        app.move_to_today(&[id]);
                        "to today"
                    }
                    TaskRef::Google { id, .. } => {
                        app.toggle_task(&id);
                        "tick"
                    }
                    r => {
                        app.delete_task(r);
                        "hide"
                    }
                };
                format!("{text} {}", of(e))
            }
            (Some(e), 10) => {
                app.duplicate_task(e);
                let mut ed = app.editor.take().unwrap();
                random_task(d, &mut ed);
                assert!(app.save_editor(&mut ed), "{:?}", ed.error);
                format!("copy {} to {} {:?} undated {}", of(e), ed.sd, time(&ed), ed.undated)
            }
            _ => "nothing".into(),
        };
        let app = &mut self.r.app;
        match app.scope.take() {
            Some(x) => {
                let scope = d.one(x.allow);
                app.run_scoped(x, scope);
                format!("{scope:?}: {what}")
            }
            None => what,
        }
    }
}

/// Changes some things in the editor of a task.
fn random_task(d: &mut Dice, ed: &mut crate::editor::Editor) {
    if d.often(20) {
        ed.title = d.one(&["Shop", "Call", "לקנות חלב", "Water the plants"]).into();
    }
    if d.often(20) {
        ed.description = d.one(&["", "https://example.com", "2 packs"]).into();
    }
    if d.often(40) {
        ed.set_day(ed.sd + Duration::days(d.below(11) - 5));
    }
    if d.often(25) {
        ed.set_all_day(!ed.all_day, 30, None);
    }
    if d.often(30) && !ed.all_day {
        ed.set_start(15 * d.below(96) as u32);
    }
    if d.often(20) {
        ed.rule = if d.often(30) { None } else { Some(d.one(&presets(ed.sd))) };
    }
    if d.often(10) && ed.rule.is_none() {
        ed.undated = !ed.undated;
    }
    if d.often(10) && (ed.rule.is_none() || !matches!(ed.task_was, Some(crate::tasks::Task::Google { .. }))) {
        ed.task_list = d.one(&["l1", "l2"]).into();
    }
    if d.often(10) {
        ed.task_hide = !ed.task_hide;
    }
}

fn some() -> Lists {
    let google = vec![
        task("a", "Call the bank", Some(0)),
        GTask { done: true, ..task("b", "Return library books", Some(-1)) },
        task("c", "Pay the rent", Some(-3)),
        task("u", "Renew passport", None),
        task("w", "Water the plants", Some(-1)),
    ];
    let here = vec![waiting("s1", "Buy a gift", 5, Some(915), None), waiting("s2", "Vitamins", 1, Some(600), Some("RRULE:FREQ=DAILY;COUNT=12")), waiting("s3", "Trash", 2, None, Some(&presets(today() + Duration::days(2))[1].to_rrule(true)))];
    let mut t = Lists::new(1250.0, 980.0, google, here);
    // (Google repeats this one itself)
    t.r.app.task_meta.insert(series_key("l1", "Water the plants"), TaskMeta { minute: Some(495), rrule: Some("RRULE:FREQ=DAILY;INTERVAL=2".into()), start: Some(today() - Duration::days(1)), ..Default::default() });
    t.r.app.rebuild_tasks();
    t.r.settle();
    t
}

fn differences(was: &[String], now: &[String]) -> Vec<String> {
    let only = |a: &[String], b: &[String], what: &str| a.iter().filter(|x| !b.contains(x)).map(|x| format!("{what} {x}")).take(6).collect::<Vec<_>>();
    let mut v = only(was, now, "missing:");
    v.extend(only(now, was, "too much:"));
    if v.is_empty() && was.len() != now.len() {
        v.push(format!("{} and {}", was.len(), now.len()));
    }
    v
}

/// Whatever is done to tasks, Google Tasks has what's on screen, and Undo brings back what was.
#[test]
fn whatever_is_done_to_tasks() {
    for seed in seeds(10, 60) {
        let d = &mut Dice::new(seed + 77);
        let mut t = some();
        t.same("at first");
        let mut done: Vec<String> = vec![];
        for _ in 0..30 {
            let was = t.shown();
            t.r.app.toast = None;
            t.r.app.forget_undo();
            let what = t.act(d);
            let said = t.said();
            done.push(format!("{what} [{said}]"));
            let about = format!("seed {seed}:\n{}", done[done.len().saturating_sub(5)..].join("\n"));
            t.same(&about);
            if said.is_empty() {
                assert!(differences(&was, &t.shown()).is_empty(), "nothing was said, {about}");
            } else if d.often(40) {
                t.r.app.undo_last();
                t.same(&format!("undone, {about}"));
                let left = differences(&was, &t.shown());
                assert!(left.is_empty(), "undone, {about}\n{left:#?}");
                done.push("undone".into());
            }
        }
    }
}

/// Where the circle of a task in the hours, in a chip or in a list is: left of its title.
fn tick(t: &Lists, title: &str) -> egui::Pos2 {
    let r = t.r.find(title);
    let circles = [crate::theme::icon::CIRCLE, crate::theme::icon::CHECKED];
    let near = |c: &egui::Rect| (c.center().y - r.center().y).abs() < 8.0 && c.center().x < r.left() + 4.0;
    let all = t.r.texts().into_iter().filter(|(s, _)| circles.iter().any(|c| s.starts_with(c))).map(|x| x.1).filter(near);
    all.max_by_key(|c| c.center().x as i32).unwrap_or_else(|| panic!("no circle at {title}: {r:?}")).center()
}

#[test]
fn ticking_tasks() {
    let mut t = some();
    let is = |t: &Lists, id: &str, done: bool| assert_eq!(t.r.app.gtask(id).unwrap().done, done, "{id}");
    // in the week
    let p = tick(&t, "Call the bank");
    t.r.click_at(p);
    t.same("ticked in the week");
    is(&t, "a", true);
    assert!(t.r.app.popup.is_none() && t.said() == "Task completed");
    // in its card, and back with Ctrl+Z
    t.r.click("Call the bank");
    t.r.click("Mark uncompleted");
    is(&t, "a", false);
    t.r.key(Key::Escape);
    t.r.ctrl(Key::Z);
    is(&t, "a", true);
    t.r.ctrl(Key::Z);
    is(&t, "a", false);
    t.same("undone");
    // in the sidebar
    assert!(t.r.has("Overdue (2)") && t.r.has("No date (1)"));
    let p = tick(&t, "Renew passport");
    t.r.click_at(p);
    t.r.shot("x-after");
    is(&t, "u", true);
    assert!(!t.r.has("No date"));
    t.r.click("Move all to today");
    assert!(!t.r.has("Overdue") && t.r.app.gtask("c").unwrap().due == Some(today()) && t.said() == "2 tasks moved to today");
    t.same("in the sidebar");
    // in the month and in the schedule
    for view in [Key::M, Key::A] {
        t.r.key(view);
        let p = tick(&t, "Call the bank");
        t.r.click_at(p);
        is(&t, "a", true);
        t.r.ctrl(Key::Z);
        is(&t, "a", false);
    }
    t.same("in the other views");
}

/// A repeating task that waits for its days: one, some or all of them.
#[test]
fn repeating_tasks() {
    let every: Vec<i64> = (1..=5).collect();
    let mut t = Lists::new(1250.0, 980.0, vec![], vec![waiting("s", "Vitamins", 1, Some(600), Some("RRULE:FREQ=DAILY;COUNT=5"))]);
    let here = |t: &Lists| t.here().into_iter().map(|x| x.1).collect::<Vec<_>>();
    assert_eq!(here(&t), [every.clone()]);
    t.r.key(Key::A);
    // the second one is skipped, and comes back
    let second = |t: &Lists| t.r.all("Vitamins")[1].center();
    let p = second(&t);
    t.r.click_at(p);
    t.r.click("Skip this one");
    assert_eq!((here(&t), t.said().as_str()), (vec![vec![1, 3, 4, 5]], "Skipped this one"));
    t.r.click("Undo");
    assert_eq!(here(&t), [every.clone()]);
    // deleting asks which ones
    for (choice, left) in [("Only this task", vec![vec![1, 3, 4, 5]]), ("This task and future ones", vec![vec![1]]), ("All of them", vec![])] {
        let p = second(&t);
        t.r.click_at(p);
        t.r.key(Key::Delete);
        t.r.click(choice);
        t.r.click("Delete");
        assert_eq!(here(&t), left, "{choice}");
        t.r.ctrl(Key::Z);
        assert_eq!(here(&t), [every.clone()]);
    }
    // another time for all of them
    let p = second(&t);
    t.r.click_at(p);
    t.r.key(Key::E);
    t.r.click("10:00");
    t.r.ctrl(Key::A);
    t.r.typing("11:30");
    t.r.key(Key::Enter);
    t.r.click("Save");
    assert_eq!(t.r.app.scope.as_ref().unwrap().allow, [Scope::This, Scope::Following, Scope::All]);
    t.r.click("All of them");
    t.r.click("OK");
    assert_eq!((t.r.app.schedule.len(), t.r.app.schedule[0].minute), (1, Some(690)));
    // one of them goes to Google Tasks now
    let p = second(&t);
    t.r.click_at(p);
    t.r.click("Add to Google Tasks now");
    assert_eq!(here(&t), [vec![1, 3, 4, 5]]);
    t.same("added");
    assert_eq!(t.there.iter().map(seen).collect::<Vec<_>>(), [format!("Vitamins in l1 {:?} \"\"", Some(today() + Duration::days(2)))]);
}

/// An event becomes a task: the event goes, and Undo brings it back.
#[test]
fn an_event_becomes_a_task() {
    let mut t = crate::edittest::Twin::new(1250.0, 980.0, vec![("work", crate::edittest::single("gym00", "Gym", today(), 1430, 9))]);
    t.r.key(Key::A);
    t.r.click("Gym");
    t.r.click(crate::theme::icon::TASK);
    assert!(t.r.app.editor.as_ref().is_some_and(|e| e.task && e.title == "Gym"));
    t.r.click("Save");
    assert!(t.there().is_empty(), "{:?}", t.there());
    let tasks = |t: &crate::edittest::Twin| t.r.app.schedule.len() + t.r.app.gtasks.len();
    assert_eq!(tasks(&t), 1);
    t.r.ctrl(Key::Z);
    t.same("undone");
    assert_eq!((tasks(&t), t.there().len()), (0, 1));
}
