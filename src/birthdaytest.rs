//! Tests of birthdays: what Google is asked for about them (the pretend one in `edittest.rs` takes
//! just what its documentation allows), and where they are in the window.

use crate::birthdays::{self, BIRTHDAYS_CAL};
use crate::calendars::CalChange;
use crate::config::View;
use crate::edits::{self, Change, Edit, Google, Job, Scope, Work, adding};
use crate::edittest::{ME, Pretend, a_birthday, day, done, gone, seen, single};
use crate::handoff::{Wanted, want};
use crate::model::*;
use crate::nettest::{Account, Online};
use crate::theme::icon;
use chrono::{Duration, NaiveDate};
use egui::{Key, vec2};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// On which days it is in these years.
fn days(g: &Pretend, from: i32, to: i32) -> Vec<String> {
    let list = g.shown(day(from, 1, 1), day(to, 12, 31));
    list.iter().map(|e| format!("{} {}", e.title, e.start_date())).collect()
}

fn strict(g: &Pretend, on: bool) {
    g.strict.store(on, Ordering::Relaxed);
}

/// Changes one (that of `year`) for all years, and takes it back again.
fn changed(g: &Pretend, year: i32, f: impl Fn(&mut Event)) -> Result<Job, String> {
    let ev = g.shown(day(year, 1, 1), day(year, 12, 31)).remove(0);
    let mut new = ev.clone();
    f(&mut new);
    let edit = Edit::Change(Box::new(Change::between(&ev, &new)));
    let job = Job::new(Work::Series { ev: Box::new(ev), edit, scope: Scope::All, new_id: edits::new_id(), tz: None });
    done(g, &job).map(|_| job)
}

fn on(d: NaiveDate) -> impl Fn(&mut Event) {
    move |e| (e.start, e.end) = (local_midnight(d), local_midnight(d + Duration::days(1)))
}

/// A new one is there every year, whether Google takes its id or not, and Undo takes it away.
#[test]
fn new_ones() {
    for refused in [false, true] {
        for (d, want) in [
            (day(2026, 12, 25), ["2026-12-25", "2027-12-25", "2028-12-25"]),
            (day(2026, 2, 28), ["2026-02-28", "2027-02-28", "2028-02-28"]),
            (day(2024, 2, 29), ["2026-02-28", "2027-02-28", "2028-02-29"]),
        ] {
            let g = Pretend::new(vec![]);
            strict(&g, refused);
            let job = Job::new(Work::Steps(vec![adding(BIRTHDAYS_CAL, birthdays::body("Dana", d, Some("5")))]));
            done(&g, &job).unwrap();
            assert_eq!(days(&g, 2026, 2028), want.map(|s| format!("Dana {s}")));
            let e = g.shown(day(2027, 1, 1), day(2027, 12, 31)).remove(0);
            assert_eq!((e.cal_id.as_str(), e.color_id.as_deref(), e.visibility.as_str()), (BIRTHDAYS_CAL, Some("5"), "private"));
            assert!(e.birthday() && e.all_day && e.transparent && e.recurring() && e.contact.is_none());
            // (Google has the first two: the one on the day is only here)
            assert_eq!(e.reminders.iter().map(|r| r.minutes).collect::<Vec<_>>(), [9540, 900, -540]);
            assert_eq!(edits::made(&job.back()).len(), 1);
            done(&g, &Job::new(Work::Back(job.back()))).unwrap();
            assert!(days(&g, 2026, 2028).is_empty());
        }
    }
}

/// The pretend Google turns down what the real one does.
#[test]
fn what_google_takes() {
    let g = Pretend::new(vec![(ME, a_birthday("dana0", "Dana", day(2020, 5, 4), Some("people/c1"))), (ME, a_birthday("mom00", "Mom", day(2020, 6, 7), None))]);
    let with = |k: &str, x: Value| {
        let mut v = birthdays::body("Kim", day(2026, 8, 9), None);
        v[k] = x;
        g.insert(BIRTHDAYS_CAL, &v).is_ok()
    };
    assert!(!with("location", json!("Home")) && !with("visibility", json!("public")) && !with("end", json!({ "date": "2026-08-11" })));
    assert!(!with("recurrence", json!(["RRULE:FREQ=YEARLY;COUNT=3"])) && !with("start", json!({ "date": "2028-02-29" })));
    assert!(!with("reminders", json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": -540 }] })));
    assert!(with("birthdayProperties", json!({ "type": "birthday" })));
    let patch = |id: &str, v: Value| g.patch(BIRTHDAYS_CAL, id, &v).is_ok();
    let june = json!({ "start": { "date": "2020-06-08" }, "end": { "date": "2020-06-09" } });
    assert!(patch("mom00", june.clone()) && !patch("dana0", june) && patch("dana0", json!({ "summary": "Dana K." })));
    assert!(!patch("mom00", json!({ "description": "x" })) && !patch("mom00_20270608", json!({ "summary": "x" })));
    assert!(g.move_to(ME, "mom00", "work").is_err() && g.delete(ME, "mom00_20270608").is_err() && g.insert("work", &birthdays::body("Kim", day(2026, 8, 9), None)).is_err());
}

/// To another day of the year, with a new name: also to February 29 and away from there.
#[test]
fn on_another_day() {
    for refused in [false, true] {
        for (was, to, want) in [
            (day(2020, 3, 5), day(2027, 7, 1), ["2026-07-01", "2027-07-01", "2028-07-01"]),
            (day(2026, 11, 5), day(2027, 1, 3), ["2026-01-03", "2027-01-03", "2028-01-03"]),
            (day(2021, 3, 5), day(2028, 2, 29), ["2026-02-28", "2027-02-28", "2028-02-29"]),
            (day(2024, 2, 29), day(2027, 2, 27), ["2026-02-27", "2027-02-27", "2028-02-27"]),
            (day(2024, 2, 29), day(2026, 2, 28), ["2026-02-28", "2027-02-28", "2028-02-28"]),
            (day(2024, 2, 29), day(2028, 2, 29), ["2026-02-28", "2027-02-28", "2028-02-29"]),
        ] {
            let about = format!("{was} to {to}, ids refused: {refused}");
            let mut v = a_birthday("dana0", "Dana", was, None);
            v["colorId"] = json!("3");
            let g = Pretend::new(vec![(ME, v)]);
            strict(&g, refused);
            let before = seen(&g.shown(day(2026, 1, 1), day(2030, 1, 1)));
            let job = changed(&g, 2027, |e| {
                on(to)(e);
                e.title = "Dana K.".into();
            });
            let job = job.unwrap_or_else(|e| panic!("{about}: {e}"));
            assert_eq!(days(&g, 2026, 2028), want.map(|s| format!("Dana K. {s}")), "{about}");
            assert!(g.shown(day(2027, 1, 1), day(2027, 12, 31))[0].color_id.as_deref() == Some("3"), "{about}");
            done(&g, &Job::new(Work::Back(job.back()))).unwrap();
            assert_eq!(seen(&g.shown(day(2026, 1, 1), day(2030, 1, 1))), before, "{about}, and back");
        }
    }
    // one from Google Contacts keeps its day
    let g = Pretend::new(vec![(ME, a_birthday("dana0", "Dana", day(2020, 5, 4), Some("people/c1")))]);
    assert!(changed(&g, 2027, on(day(2027, 5, 5))).err().unwrap().contains("400"));
    assert!(changed(&g, 2027, |e| e.color_id = Some("7".into())).is_ok());
}

/// Deleting one, and Undo: if Google doesn't bring it back, there's a new one like it.
#[test]
fn deleted_and_back() {
    for refused in [false, true] {
        let g = Pretend::new(vec![(ME, a_birthday("dana0", "Dana", day(2020, 5, 4), Some("people/c1"))), (ME, a_birthday("kim00", "Kim", day(2024, 2, 29), None))]);
        strict(&g, refused);
        let before = days(&g, 2026, 2028);
        for i in [0, 2] {
            // (Kim's comes first, in February)
            let ev = g.shown(day(2026, 1, 1), day(2026, 12, 31)).remove(i / 2);
            let job = Job::new(Work::Series { ev: Box::new(ev.clone()), edit: Edit::Delete, scope: Scope::All, new_id: edits::new_id(), tz: None });
            done(&g, &job).unwrap();
            assert_eq!(days(&g, 2026, 2028), before.iter().filter(|s| !s.starts_with(&ev.title)).cloned().collect::<Vec<_>>());
            done(&g, &Job::new(Work::Back(job.back()))).unwrap();
            assert_eq!(days(&g, 2026, 2028), before, "ids refused: {refused}");
        }
    }
}

// ---------------------------------------------------------------------------
// In the window

/// Dana's from Google Contacts, Mom's and one in Hebrew (all on days of this month in 2026), and an
/// event.
fn account() -> Arc<Account> {
    NOW.set(day(2026, 12, 8).and_hms_opt(9, 0, 0));
    Account::new(vec![
        (ME, a_birthday("dana0", "Dana's birthday", day(2020, 12, 10), Some("people/c1"))),
        (ME, a_birthday("mom00", "Mom", day(2019, 12, 11), None)),
        (ME, a_birthday("safta", "יום הולדת לסבתא", day(2022, 12, 11), None)),
        (ME, single("gym00", "Gym", day(2026, 12, 11), 600, 60)),
        ("work", single("conf0", "Conference", day(2026, 12, 11), 0, 0)),
    ])
}

/// Pictures of them all over the app.
#[test]
#[ignore]
fn birthday_looks() {
    for dark in [true, false] {
        let name = |s: &str| format!("bd-{s}-{}", if dark { "dark" } else { "light" });
        let mut o = Online::new(1250.0, 820.0, account());
        crate::app::apply_theme(&o.r.ctx, if dark { crate::config::ThemePref::Dark } else { crate::config::ThemePref::Light });
        o.r.settle();
        o.r.wait = 16;
        o.r.shot(&name("week"));
        let row = o.r.find("Birthdays").center();
        o.r.move_to(row);
        o.r.frames(50);
        o.r.shot(&name("tip"));
        o.r.right_click_at(row);
        o.r.shot(&name("menu"));
        o.r.click("Add a birthday…");
        o.r.shot(&name("new"));
        o.r.typing("Kim's birthday");
        o.r.key(Key::Tab);
        o.r.typing("29/2");
        o.r.shot(&name("typed"));
        o.r.key(Key::Escape); // (out of the box)
        o.r.key(Key::Escape);
        o.r.app.toast = None;
        for (view, n) in [(View::Month, "month"), (View::Schedule, "schedule"), (View::Day, "day"), (View::Year, "year")] {
            o.r.app.settings.view = view;
            o.quiet(n);
            o.r.settle();
            o.r.shot(&name(n));
        }
        o.r.app.settings.view = View::Month;
        o.r.settle();
        o.r.click("Mom");
        o.r.shot(&name("card"));
        o.r.key(Key::E);
        o.quiet("the series");
        o.r.settle();
        o.r.shot(&name("edit"));
        o.r.click("December 11");
        o.r.shot(&name("edit-day"));
        o.r.key(Key::Escape);
        o.r.key(Key::Escape);
        o.r.click("Dana's birthday");
        o.r.shot(&name("contact"));
        o.r.key(Key::E);
        o.quiet("the series");
        o.r.settle();
        o.r.shot(&name("contact-edit"));
        o.r.key(Key::Escape);
        let p = o.r.find("יום הולדת לסבתא").center();
        o.r.right_click_at(p);
        o.r.shot(&name("event-menu"));
        o.r.key(Key::Escape);
        o.r.click("Mom");
        o.r.key(Key::Delete);
        o.r.shot(&name("delete"));
        o.r.key(Key::Escape);
        let p = o.r.find("17").center();
        o.r.right_click_at(p + egui::vec2(0.0, 40.0));
        o.r.shot(&name("day-menu"));
        o.r.key(Key::Escape);
        o.r.key(Key::Slash);
        o.r.typing("birthday");
        o.r.key(Key::Enter);
        o.quiet("search");
        o.r.settle();
        o.r.shot(&name("search"));
    }
}

/// The app with these, showing a month.
fn month() -> Online {
    let mut o = Online::new(1250.0, 860.0, account());
    o.r.wait = 16;
    o.r.app.settings.view = View::Month;
    o.settled("at first");
    o
}

/// How often this is written in the calendar (not in the list on the left).
fn times(o: &Online, text: &str) -> usize {
    o.r.all(text).iter().filter(|b| b.left() > 256.0).count()
}

/// The birthdays at Google, and since when they're there.
fn there(o: &Online) -> Vec<String> {
    let all = o.a.g.events.lock().unwrap();
    let mut v: Vec<String> = all.values().filter(|v| birthdays::is(v) && !gone(v)).map(|v| format!("{} {}", v["summary"].as_str().unwrap(), v["start"]["date"].as_str().unwrap())).collect();
    v.sort();
    v
}

/// They're a calendar of their own: it can be hidden, and has its own color.
#[test]
fn in_the_list() {
    let mut o = month();
    let all = |o: &Online| ["Dana's birthday", "Mom", "יום הולדת לסבתא", "Gym", "Conference"].map(|t| times(o, t));
    assert_eq!(all(&o), [1; 5]);
    assert_eq!(o.r.all(icon::CAKE).len(), 3);
    o.r.click("Birthdays");
    assert_eq!(all(&o), [0, 0, 0, 1, 1]);
    o.r.key(Key::Slash);
    o.r.typing("birthday");
    o.r.key(Key::Enter);
    o.quiet("search");
    assert!(o.r.has("No matching events"), "what's hidden isn't found");
    o.r.key(Key::Escape);
    o.r.key(Key::Escape);
    o.r.click("Birthdays");
    assert_eq!(all(&o), [1; 5]);
    // without the calendar Google has them in
    o.r.click(ME);
    assert_eq!(all(&o), [1, 1, 1, 0, 1]);
    o.of_calendar("Birthdays", "Display this only");
    assert_eq!(all(&o), [1, 1, 1, 0, 0]);
    o.of_calendar("Birthdays", "Show all calendars");
    assert_eq!(all(&o), [1; 5]);
    // each is found once a year, not in both calendars
    o.r.key(Key::Slash);
    o.r.typing("Mom");
    o.r.key(Key::Enter);
    o.quiet("search");
    let mut found: Vec<String> = o.r.app.search.results.iter().flatten().map(|e| format!("{} {}", e.cal_id, e.start_date())).collect();
    found.sort();
    assert_eq!(found, [2024, 2025, 2026, 2027].map(|y| format!("{BIRTHDAYS_CAL} {y}-12-11")));
    o.r.key(Key::Escape);
    o.r.key(Key::Escape);
    // (there's nothing else to change about it)
    let p = o.r.find("Birthdays").center();
    o.r.right_click_at(p);
    assert!(o.r.has("Add a birthday…") && !o.r.has("Rename…") && !o.r.has("Default notifications…") && !o.r.has("Remove from the list"));
    o.r.key(Key::Escape);
    let color = |o: &Online| o.r.app.ev_color(o.r.app.buckets.values().flatten().find(|e| e.title == "Mom").unwrap());
    assert_eq!(color(&o), rgb([0x33, 0xb6, 0x79]));
    o.r.app.change_calendar(CalChange::Color(BIRTHDAYS_CAL.into(), [1, 2, 3]), "Calendar color changed");
    o.r.app.refresh();
    o.settled("another color");
    assert_eq!((color(&o), o.r.app.settings.birthdays_color), (rgb([1, 2, 3]), Some([1, 2, 3])));
    o.r.ctrl(Key::Z);
    assert_eq!(color(&o), rgb([0x33, 0xb6, 0x79]));
    let asked = o.a.log.lock().unwrap().join("\n");
    assert!(!asked.contains("__birthdays") && !asked.contains("PATCH"), "{asked}");
}

/// A click on one in the today widget, or on a reminder of it.
#[test]
fn opened_from_outside_the_window() {
    let mut o = month();
    for (year, view) in [(2026, View::Month), (2027, View::Month), (2026, View::Week), (2026, View::Year)] {
        o.r.app.settings.view = view;
        let (id, day) = (format!("mom00_{year}1211"), day(year, 12, 11));
        want(Wanted { key: (BIRTHDAYS_CAL.into(), id.clone()), day });
        o.quiet("a click elsewhere");
        // (in the year view, where no event is drawn, it takes a moment)
        let from = std::time::Instant::now();
        while o.r.app.looking.is_some() && from.elapsed().as_secs() < 5 {
            o.r.frames(1);
        }
        o.r.settle();
        assert_eq!(o.r.app.popup.as_ref().map(|p| p.key.clone()), Some((BIRTHDAYS_CAL.to_string(), id)), "{year}, {view:?}");
        assert!(o.r.has("Every year") && o.said().is_empty());
        o.r.key(Key::Escape);
    }
}

/// What an older version saved has them in the main calendar.
#[test]
fn saved_by_an_older_version() {
    let mut o = month();
    o.a.offline.store(true, Ordering::Relaxed);
    let app = &mut o.r.app;
    app.calendars.retain(|c| c.id != BIRTHDAYS_CAL);
    let mut old: Vec<_> = app.buckets.extract_if(|k, _| k.0 == BIRTHDAYS_CAL).collect();
    old.iter_mut().flat_map(|(_, v)| v).for_each(|e| e.cal_id = ME.into());
    old.into_iter().for_each(|((_, ym), v)| app.buckets.entry((ME.into(), ym)).or_default().extend(v));
    o.r.settle();
    assert!(times(&o, "Mom") == 1 && !o.r.has("Birthdays"));
    o.a.offline.store(false, Ordering::Relaxed);
    o.r.app.refresh();
    o.settled("read again");
    assert!(times(&o, "Mom") == 1 && o.r.has("Birthdays"));
}

/// New ones: from the list, or for a day in the calendar.
#[test]
fn adding_one() {
    for refused in [false, true] {
        let mut o = month();
        strict(&o.a.g, refused);
        let before = there(&o);
        let with = |new: &str| {
            let mut v = before.clone();
            v.push(new.into());
            v.sort();
            v
        };
        // its day is typed, and there's nothing else to do
        o.of_calendar("Birthdays", "Add a birthday…");
        assert!(o.r.has("New birthday") && o.r.has("December 8") && o.r.has("every year"));
        o.r.key(Key::Enter);
        assert!(o.r.has("Whose birthday is it?"));
        o.r.click("Dana's birthday"); // (in the empty box)
        o.r.typing("Kim");
        o.r.key(Key::Tab);
        o.r.typing("25/1");
        assert!(o.r.has("January 25") && o.r.has("January 2027"));
        o.r.key(Key::Enter);
        assert!(o.r.has("January 25") && !o.r.has("January 2027"), "the day is chosen");
        o.r.ctrl(Key::Enter);
        assert_eq!(o.said(), "Birthday added");
        o.settled("Kim");
        assert_eq!(there(&o), with("Kim 2027-01-25"));
        o.r.key(Key::J);
        o.settled("January");
        assert_eq!(times(&o, "Kim"), 1);
        o.r.ctrl(Key::Z);
        assert_eq!((o.said().as_str(), times(&o, "Kim")), ("Birthday removed again", 0));
        o.settled("not Kim");
        assert_eq!(there(&o), before);
        o.r.key(Key::T);

        // on a day of the month, with the mouse; while the birthdays are hidden and there's no connection
        o.r.click("Birthdays");
        assert_eq!(times(&o, "Mom"), 0);
        o.a.offline.store(true, Ordering::Relaxed);
        let p = o.r.all("17").into_iter().rfind(|b| b.left() > 256.0).unwrap().center();
        o.r.right_click_at(p + vec2(0.0, 40.0));
        o.r.click("New birthday");
        assert!(o.r.has("December 17"));
        o.r.typing("יום הולדת לעומר");
        o.r.key(Key::Enter);
        assert_eq!((times(&o, "יום הולדת לעומר"), times(&o, "Mom")), (1, 1));
        o.a.offline.store(false, Ordering::Relaxed);
        o.r.app.refresh();
        o.settled("Omer");
        assert_eq!(there(&o), with("יום הולדת לעומר 2026-12-17"));

        // February 29 was there in 2024 last, and is on the 28th until 2028
        o.of_calendar("Birthdays", "Add a birthday…");
        o.r.typing("Leah");
        o.r.key(Key::Tab);
        o.r.typing("29/2");
        assert!(o.r.has("February 29") && o.r.has("February 2028"));
        o.r.click("Save");
        o.settled("Leah");
        assert!(there(&o).contains(&"Leah 2024-02-29".to_string()));
        o.r.app.go_to(day(2027, 2, 10));
        o.settled("February");
        o.r.click("Leah");
        assert!(o.r.has("Sunday, February 28") && o.r.has("Annually on the last day of February"));
    }
}

/// The card of one, and what can be changed about it: always for every year.
#[test]
fn changing_one() {
    for refused in [false, true] {
        let mut o = month();
        strict(&o.a.g, refused);
        let before = there(&o);
        o.r.click("Mom");
        for t in ["Every year", "Birthdays", "Notification 1 week before at 09:00", "Notification on the day at 09:00"] {
            assert!(o.r.has(t), "{t}");
        }
        assert!(!o.r.has("Free") && !o.r.has(icon::TASK) && !o.r.has("From Google Contacts"));
        // a new name and day
        o.r.key(Key::E);
        o.quiet("the series");
        assert!(o.r.has("Edit birthday") && o.r.has("December 11") && !o.r.has("only on this PC"));
        o.r.key(Key::End);
        o.r.typing("my");
        // (the days are all there at once, on a slow PC too)
        (o.r.wait, o.r.pace) = (1, 1.0 / 20.0);
        o.r.click("December 11");
        o.r.rest("choosing the day");
        (o.r.wait, o.r.pace) = (16, 1.0 / 60.0);
        let p = o.r.all("22").into_iter().next_back().unwrap().center();
        o.r.click_at(p);
        assert!(o.r.has("December 22"));
        o.r.ctrl(Key::Enter);
        assert_eq!((o.said().as_str(), times(&o, "Mommy"), times(&o, "Mom")), ("Birthday saved", 1, 0));
        assert!(o.r.app.scope.is_none(), "nothing to ask");
        o.settled("Mommy");
        assert!(there(&o).contains(&"Mommy 2019-12-22".to_string()));
        o.r.ctrl(Key::Z);
        o.settled("Mom again");
        assert_eq!(there(&o), before);
        // the color, from its menu
        let p = o.r.find("Mom").center();
        o.r.right_click_at(p);
        assert!(o.r.has("Delete") && !o.r.has("Duplicate") && !o.r.has("Convert to task"));
        o.r.click("Work");
        assert_eq!(o.said(), "Color changed");
        o.settled("red");
        assert_eq!(o.a.g.events.lock().unwrap()[&(ME.to_string(), "mom00".to_string())]["colorId"], "11");
        o.r.ctrl(Key::Z);
        o.settled("not red");
        // gone from every year, after a question
        o.r.click("Mom");
        o.r.key(Key::Delete);
        assert!(o.r.has("Delete this birthday?") && o.r.has("It's gone from every year then.") && !o.r.has("Only this event"));
        o.r.key(Key::Escape);
        assert_eq!(times(&o, "Mom"), 1);
        o.r.click("Mom");
        o.r.key(Key::Delete);
        o.r.click("Delete");
        assert_eq!((o.said().as_str(), times(&o, "Mom")), ("Birthday deleted", 0));
        o.settled("deleted");
        assert_eq!(there(&o).len(), 2);
        o.r.ctrl(Key::Z);
        assert_eq!((o.said().as_str(), times(&o, "Mom")), ("Birthday restored", 1));
        o.settled("restored");
        assert_eq!(there(&o), before);
        // it stays where it is when it's dragged by accident
        let (from, to) = (o.r.find("Mom").center(), o.r.find("23").center() + vec2(0.0, 40.0));
        o.r.drag(from, to);
        assert!(o.r.app.scope.is_none() && o.r.app.changes.count() == 0);
        o.r.key(Key::Escape);
        o.settled("dragged");
        assert_eq!((there(&o), times(&o, "Mom")), (before, 1));
    }
}

/// The day of a contact's is changed in Google Contacts.
#[test]
fn from_google_contacts() {
    let mut o = month();
    o.r.click("Dana's birthday");
    crate::outside::noted();
    o.r.click("From Google Contacts");
    assert_eq!(crate::outside::noted(), ["https://contacts.google.com/person/c1"]);
    o.r.key(Key::E);
    o.quiet("the series");
    o.r.click("December 10"); // (that's no button)
    assert!(!o.r.has("25/12, or choose it below"));
    o.r.click("Change the day there");
    assert_eq!(crate::outside::noted(), ["https://contacts.google.com/person/c1"]);
    o.r.click("Save"); // (nothing was changed)
    assert_eq!((o.said().as_str(), o.a.g.log.lock().unwrap().len()), ("", 0));
    // but it can have another name here
    o.r.click("Dana's birthday");
    o.r.key(Key::E);
    o.quiet("the series");
    o.r.key(Key::End);
    o.r.typing("!");
    o.r.key(Key::Enter);
    o.settled("another name");
    assert!(there(&o).contains(&"Dana's birthday! 2020-12-10".to_string()));
    o.r.click("Dana's birthday!");
    o.r.key(Key::Delete);
    assert!(o.r.has("Google Contacts still has it."));
}

/// One on February 29, seen in a year without that day.
#[test]
fn on_the_last_day_of_february() {
    NOW.set(day(2027, 2, 10).and_hms_opt(9, 0, 0));
    let a = Account::new(vec![(ME, a_birthday("leah0", "Leah", day(2016, 2, 29), None))]);
    let mut o = Online::new(1250.0, 860.0, a);
    o.r.wait = 16;
    o.r.app.settings.view = View::Month;
    o.settled("at first");
    let open = |o: &mut Online| {
        o.r.click("Leah");
        o.r.key(Key::E);
        o.quiet("the series");
        o.r.settle();
    };
    open(&mut o);
    o.r.click("February 29");
    o.r.key(Key::Escape); // (there's nothing to save)
    assert!(o.r.app.editor.is_none() && o.said().is_empty());
    // it was the 28th after all
    open(&mut o);
    o.r.click("February 29");
    let p = o.r.all("28").into_iter().next_back().unwrap().center();
    o.r.click_at(p);
    assert!(o.r.has("February 28") && !o.r.has("February 29"));
    o.r.click("Save");
    assert_eq!((o.said().as_str(), times(&o, "Leah")), ("Birthday saved", 1));
    o.settled("the 28th");
    assert_eq!(there(&o), ["Leah 2016-02-28"]);
    o.r.app.go_to(day(2028, 2, 10));
    o.settled("a leap year");
    assert_eq!(o.r.app.events_between(day(2028, 2, 28), day(2028, 2, 29)).iter().map(|e| e.start_date()).collect::<Vec<_>>(), [day(2028, 2, 28)]);
    o.r.ctrl(Key::Z);
    o.settled("the 29th");
    assert_eq!(there(&o), ["Leah 2016-02-29"]);
    assert_eq!(o.r.app.events_between(day(2028, 2, 28), day(2028, 2, 29)).iter().map(|e| e.start_date()).collect::<Vec<_>>(), [day(2028, 2, 29)]);
}
