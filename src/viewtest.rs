//! Tests of the main window: runs the whole app without a window (see `uitest.rs`) and clicks,
//! drags and types in its views, cards and dialogs.

use crate::config::View;
use crate::edits::Scope;
use crate::edittest::{Dice, Twin, repeating, seeds, single, some_events};
use crate::model::*;
use crate::uitest::Rig;
use chrono::{Datelike, Duration, NaiveDate, Weekday};
use egui::{Key, Pos2, pos2, vec2};
use serde_json::{Value, json};

const ME: &str = "me@example.com";

fn today() -> NaiveDate {
    right_now().date_naive()
}

/// An event `day` days from today. `start` and `len` in minutes; no length: all day.
fn event(cal: &str, title: &str, day: i64, start: i64, len: i64) -> Event {
    let d = today() + Duration::days(day);
    let (s, e) = if len == 0 { (local_midnight(d), local_midnight(d + Duration::days(start.max(1)))) } else { (local_at(d, start), local_at(d, start + len)) };
    Event { id: format!("{title}-{day}-{start}"), cal_id: cal.into(), title: title.into(), start: s, end: e, all_day: len == 0, self_organizer: true, use_default_reminders: true, guests_can_invite: true, guests_can_see: true, ..Default::default() }
}

/// The app with an empty calendar.
fn clean(w: f32, h: f32, dark: bool) -> Rig {
    crate::uitest::in_the_morning();
    let mut r = Rig::new(w, h, dark);
    r.app.toast = None;
    r.app.buckets.clear();
    r.app.gtasks.clear();
    r.app.schedule.clear();
    r.app.task_meta.clear();
    r.app.rebuild_tasks();
    r.settle();
    r
}

/// A week with a lot in it.
fn busy(w: f32, h: f32, dark: bool) -> Rig {
    let mut r = clean(w, h, dark);
    let first = -(week_start(today(), r.app.settings.week_starts_monday) - today()).num_days();
    let mut add = |cal: &str, title: &str, day: i64, start: i64, len: i64| r.app.insert_local(event(cal, title, day - first, start, len));
    for (cal, title, day, days) in [
        ("family", "Trip to the coast", 1, 3),
        ("holidays", "Holiday", 2, 1),
        (ME, "Pay rent", 2, 1),
        ("family", "יום הולדת לאמא", 2, 1),
        ("work", "Conference", 2, 4),
        ("work", "Release day", 2, 1),
        ("work", "On call", 4, 2),
        (ME, "Vacation", 5, 5),
    ] {
        add(cal, title, day, days, 0);
    }
    for d in 0..7 {
        add("work", "Standup", d, 9 * 60 + 30, 15);
        add("work", "Design review", d, 11 * 60, 60);
        add(ME, "פגישה עם Dan בשעה 12:30", d, 11 * 60 + 30, 90);
        add("family", "Dinner with parents", d, 19 * 60, 120);
        if d % 2 == 0 {
            add("work", "Focus time", d, 14 * 60, 120);
            add("work", "Customer call", d, 14 * 60 + 30, 45);
            add(ME, "Gym", d, 7 * 60, 60);
            add("work", "Quick sync", d, 16 * 60, 15);
            add("work", "Another sync", d, 16 * 60 + 15, 15);
        }
    }
    r.settle();
    r
}

/// Pictures of the views, the cards and the dialogs.
#[test]
#[ignore]
fn view_looks() {
    use crate::app::Action;
    for dark in [true, false] {
        let name = |s: &str| format!("view-{s}-{}", if dark { "dark" } else { "light" });
        let mut r = busy(1250.0, 820.0, dark);
        r.shot(&name("week"));
        r.app.strip_open = true;
        r.settle();
        r.shot(&name("week-strip"));
        r.app.strip_open = false;
        r.settle();
        // the quick card
        r.click_at(pos2(800.0, 600.0));
        r.typing("Lunch");
        r.shot(&name("quick"));
        r.click("Task");
        r.shot(&name("quick-task"));
        r.key(Key::Escape);
        r.key(Key::Escape);
        r.app.toast = None;
        for (view, n) in [(View::Month, "month"), (View::Schedule, "schedule"), (View::Day, "day"), (View::FourDays, "custom"), (View::Year, "year")] {
            r.app.settings.view = view;
            r.app.scroll_to_now = true;
            r.settle();
            r.shot(&name(n));
        }
        r.app.settings.view = View::Month;
        r.settle();
        let more = r.texts().into_iter().find(|t| t.0.ends_with(" more")).unwrap().1;
        r.click_at(more.center());
        r.shot(&name("day-list"));
        let row = r.texts().into_iter().rfind(|t| t.0 == "Design review").unwrap().1;
        r.click_at(row.center());
        r.shot(&name("day-list-popup"));
        r.key(Key::Escape);
        r.key(Key::Escape);
        // calendars
        let row = r.find("Family");
        r.move_to(row.center());
        r.settle();
        r.shot(&name("calendar-hover"));
        r.right_click_at(row.center());
        r.shot(&name("calendar-menu"));
        r.click("Default notifications…");
        r.click("Add notification");
        r.shot(&name("calendar-reminders"));
        r.key(Key::Escape);
        // search
        r.key(Key::Slash);
        r.typing("sync");
        r.key(Key::Enter);
        r.shot(&name("search"));
        r.key(Key::Escape);
        r.key(Key::Escape);
        r.key(Key::G);
        r.typing("friday");
        r.shot(&name("go-to"));
        r.key(Key::Escape);
        r.key(Key::Questionmark);
        r.shot(&name("help"));
        r.key(Key::Escape);
        // a card with everything on it
        r.app.settings.view = View::Week;
        let mut ev = event("work", "Planning day", 0, 14 * 60, 180);
        ev.location = "Room 4, Herzl 12".into();
        ev.meet = Some("https://meet.google.com/abc-defg-hij".into());
        ev.description = "Bring your notes.\nhttps://example.com/agenda".into();
        ev.reminders = vec![Reminder { method: "popup".into(), minutes: 30 }, Reminder { method: "email".into(), minutes: 1440 }];
        (ev.use_default_reminders, ev.notify_end) = (false, true);
        ev.attachments = vec![Attachment { title: "Slides".into(), url: "https://drive.google.com/open?id=1".into(), ..Default::default() }];
        let guest = |(i, (name, status)): (usize, &(&str, &str))| Attendee { email: format!("guest{i}@example.com"), name: (!name.is_empty()).then(|| name.to_string()), status: status.to_string(), is_self: i == 1, organizer: i == 0, optional: i == 4 };
        ev.attendees = [("Sam Lee", "accepted"), ("Alex Doe", "needsAction"), ("דנה כהן", "tentative"), ("", "declined"), ("Robin", "accepted"), ("Kim", "needsAction")].iter().enumerate().map(guest).collect();
        ev.self_organizer = false;
        r.app.insert_local(ev.clone());
        r.app.actions.push(Action::Popup(ev.key(), egui::Rect::from_min_size(pos2(972.0, 560.0), vec2(110.0, 140.0))));
        r.settle();
        r.shot(&name("card"));
        r.key(Key::Escape);
        r.app.remove_local(&ev.key());
        // and one in Hebrew
        ev.title = "ארוחת ערב משפחתית אצל סבא וסבתא, לא לשכוח להביא את העוגה עם Dan בשעה 18:30".into();
        ev.location = "רחוב הרצל 12, תל אביב".into();
        ev.description = "להביא:\n- יין\n- עוגה מהקונדיטוריה ליד Azrieli עד השעה 17:00, כי אחר כך היא סגורה\n- משחקים".into();
        ev.meet = None;
        r.app.insert_local(ev.clone());
        r.app.actions.push(Action::Popup(ev.key(), egui::Rect::from_min_size(pos2(972.0, 560.0), vec2(110.0, 140.0))));
        r.settle();
        r.shot(&name("card-hebrew"));
        r.key(Key::Escape);
        r.app.remove_local(&ev.key());
        // the editor
        r.settle();
        let ev = event("work", "Design review", 0, 11 * 60, 60);
        r.app.actions.push(Action::Edit(ev.key()));
        r.settle();
        r.shot(&name("editor"));
        r.key(Key::Escape);
        r.key(Key::Escape);
    }
    // tasks and short events, zoomed out and in
    for (high, dark) in [(24.0, false), (32.0, true), (40.0, false), (48.0, true), (64.0, false)] {
        let mut r = Rig::new(1250.0, 820.0, dark);
        r.app.settings.hour_height = high;
        r.app.scroll_to_now = true;
        r.settle();
        r.shot(&format!("view-zoom-{high}"));
    }
    for (w, h, n) in [(660.0, 480.0, "small"), (900.0, 600.0, "medium"), (1920.0, 1080.0, "big")] {
        let mut r = busy(w, h, true);
        for (view, v) in [(View::Week, "week"), (View::Month, "month"), (View::Schedule, "schedule"), (View::Day, "day"), (View::Year, "year")] {
            r.app.settings.view = view;
            r.app.scroll_to_now = true;
            r.settle();
            r.shot(&format!("view-{n}-{v}"));
        }
        r.app.settings.view = View::Week;
        r.settle();
        r.click_at(pos2(w - 150.0, h - 150.0));
        r.typing("Lunch");
        r.shot(&format!("view-{n}-quick"));
    }
}

/// Pictures of the app when everything in it is written in Hebrew, some of it with English inside.
#[test]
#[ignore]
fn hebrew_looks() {
    use crate::app::Action;
    use crate::config::Label;
    use crate::tasks::{GTask, SchedTask, TaskList};
    let mut r = clean(1250.0, 860.0, false);
    let shot = |r: &mut Rig, n: &str| {
        r.settle();
        r.shot(&format!("heb-{n}"));
    };
    for (id, name) in [(ME, "אישי"), ("work", "עבודה – צוות Backend"), ("family", "משפחה"), ("holidays", "חגים בישראל")] {
        r.app.calendars.iter_mut().find(|c| c.id == id).unwrap().name = name.into();
    }
    r.app.settings.labels = [("כושר", "4"), ("לימודים (Python)", "11"), ("כספים", "5"), ("בריאות", "2")].map(|(n, c)| Label { name: n.into(), color: c.into() }).to_vec();
    let mut add = |cal: &str, title: &str, day: i64, start: i64, len: i64| r.app.insert_local(event(cal, title, day, start, len));
    for (cal, title, day, days) in [("family", "טיול לצפון עם כולם", 0, 3), ("holidays", "חנוכה", -2, 1), (ME, "לשלם שכר דירה", 1, 1), ("work", "כנס Rust בתל אביב", -4, 4)] {
        add(cal, title, day, days, 0);
    }
    for d in -5..8 {
        add("work", "ישיבת צוות", d, 9 * 60 + 30, 15);
        add("work", "סקירת עיצוב עם Dan", d, 11 * 60, 60);
        if d % 2 == 0 {
            add(ME, "רופא", d, 11 * 60 + 30, 45);
            add("family", "ארוחת ערב אצל ההורים בשעה 19:00", d, 19 * 60, 120);
        }
    }
    let mut ev = event("work", "פגישה עם Sam Lee על הפרויקט", 0, 14 * 60, 90);
    ev.location = "רחוב הרצל 12, תל אביב".into();
    ev.description = "סדר יום:\n1. מה עשינו\n2. מה הלאה עם ה-API\nhttps://example.com/agenda".into();
    ev.color_id = Some("11".into());
    ev.attendees = [("אלכס", "accepted"), ("דנה כהן", "tentative"), ("Sam Lee", "needsAction")].iter().enumerate().map(|(i, (n, s))| Attendee { email: format!("g{i}@example.com"), name: Some(n.to_string()), status: s.to_string(), is_self: i == 0, organizer: i == 0, ..Default::default() }).collect();
    ev.attachments = vec![Attachment { title: "מצגת סופית v2.pdf".into(), url: "https://drive.google.com/open?id=1".into(), ..Default::default() }];
    r.app.insert_local(ev.clone());
    r.app.task_lists = vec![TaskList { id: "l1".into(), title: "המשימות שלי".into() }, TaskList { id: "l2".into(), title: "קניות".into() }];
    let task = |id: &str, title: &str, due: Option<i64>| GTask { id: id.into(), list: "l1".into(), title: title.into(), notes: "לא לשכוח את המספר 123-456".into(), due: due.map(|n| today() + Duration::days(n)), ..Default::default() };
    r.app.gtasks = vec![task("a", "להתקשר לבנק", Some(-2)), task("b", "חשבון חשמל עד 25/12", Some(-1)), task("c", "לקנות מתנה לדנה", None), task("d", "Renew דרכון", None), task("e", "כביסה", Some(0))];
    r.app.schedule = vec![SchedTask { id: "s".into(), list: "l1".into(), title: "להשקות את העציצים".into(), notes: String::new(), date: today(), minute: Some(8 * 60), rrule: Some("RRULE:FREQ=DAILY;INTERVAL=2".into()), last_created: None, skip: vec![], tried: false }];
    r.app.rebuild_tasks();
    r.app.scroll_to_now = true;
    shot(&mut r, "week");
    r.click_at(pos2(1050.0, 700.0));
    r.typing("ארוחה עם Dan");
    shot(&mut r, "quick");
    r.key(Key::Escape);
    r.key(Key::Escape);
    let anchor = egui::Rect::from_min_size(pos2(972.0, 400.0), vec2(110.0, 60.0));
    r.app.actions.push(Action::Popup(ev.key(), anchor));
    shot(&mut r, "card");
    r.key(Key::E);
    shot(&mut r, "editor");
    r.key(Key::Escape);
    r.key(Key::Escape);
    for (id, n) in [("t|l1|a", "task"), ("s|s|", "sched")] {
        if let Some(t) = r.app.buckets.values().flatten().find(|e| e.id.starts_with(id)).map(|e| e.key()) {
            r.app.actions.push(Action::Popup(t, anchor));
            shot(&mut r, &format!("{n}-card"));
            r.key(Key::E);
            shot(&mut r, &format!("{n}-editor"));
            r.key(Key::Escape);
            r.key(Key::Escape);
        }
    }
    let tile = r.texts().into_iter().rfind(|(t, p)| crate::bidi::has_rtl(t) && p.left() > 300.0 && p.top() > 300.0).unwrap().1;
    r.right_click_at(tile.center());
    shot(&mut r, "menu");
    r.key(Key::Escape);
    let row = r.texts().into_iter().find(|(t, p)| t.contains("Backend") && p.left() < 250.0).unwrap().1;
    for n in ["Rename…", "Default notifications…"] {
        r.right_click_at(row.center());
        if n == "Rename…" {
            shot(&mut r, "calendar-menu");
        }
        r.click(n);
        shot(&mut r, &n.to_lowercase().replace([' ', '…'], ""));
        r.key(Key::Escape);
        r.key(Key::Escape);
    }
    r.app.modal = Some(crate::app::Modal::Labels);
    shot(&mut r, "labels");
    r.key(Key::Escape);
    let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:1\nSUMMARY:מסיבת יום הולדת\nDTSTART:20261230T170000Z\nDTEND:20261230T190000Z\nEND:VEVENT\nBEGIN:VEVENT\nUID:2\nSUMMARY:Lunch עם דנה\nDTSTART;VALUE=DATE:20261231\nEND:VEVENT\nEND:VCALENDAR\n";
    let items = crate::ics::parse(ics.as_bytes()).items;
    r.app.modal = Some(crate::app::Modal::Import { name: "אירועים 2026.ics".into(), items, skipped: 0, cal: "work".into() });
    shot(&mut r, "import");
    r.key(Key::Escape);
    r.key(Key::Slash);
    r.typing("עם");
    r.key(Key::Enter);
    shot(&mut r, "search");
    r.key(Key::Escape);
    r.key(Key::Escape);
    for (k, n) in [(Key::M, "month"), (Key::A, "schedule"), (Key::D, "day")] {
        r.key(k);
        shot(&mut r, n);
    }
    r.key(Key::M);
    r.app.actions.push(Action::ShowDay(today(), egui::Rect::from_min_size(pos2(600.0, 300.0), vec2(100.0, 20.0))));
    shot(&mut r, "day-list");
}

/// What was written in a text box for one event is no business of the next one: Ctrl+Z doesn't
/// bring it back, and the cursor is at the end of the title.
#[test]
fn text_boxes_start_afresh() {
    use crate::app::Action;
    let mut r = clean(1250.0, 860.0, false);
    let (a, b) = (event("work", "Short", 0, 14 * 60, 60), event("work", "A longer title", 0, 17 * 60, 60));
    let anchor = egui::Rect::from_min_size(pos2(1000.0, 300.0), vec2(110.0, 40.0));
    for ev in [&a, &b] {
        r.app.insert_local(ev.clone());
    }
    r.settle();
    let open = |r: &mut Rig, ev: &Event| {
        r.app.actions.push(Action::Popup(ev.key(), anchor));
        r.settle();
        r.key(Key::E);
    };
    let title = |r: &Rig| r.app.editor.as_ref().unwrap().title.clone();
    open(&mut r, &a);
    r.typing(" one");
    NOW.set(NOW.get().map(|n| n + Duration::seconds(5)));
    r.frames(5);
    r.typing(" more");
    assert_eq!(title(&r), "Short one more");
    r.ctrl(Key::Z);
    assert_ne!(title(&r), "Short one more"); // (in the same box it does what it always does)
    r.key(Key::Escape);
    r.key(Key::Escape);
    assert!(r.app.editor.is_none());
    open(&mut r, &b);
    r.ctrl(Key::Z);
    r.ctrl(Key::Z);
    assert_eq!(title(&r), "A longer title");
    r.typing("!");
    assert_eq!(title(&r), "A longer title!");
}

/// What's written in Hebrew stands beside its mark, icon or time, like anything else.
#[test]
fn hebrew_names_beside_their_marks() {
    use crate::app::Action;
    let mut r = clean(1250.0, 900.0, false);
    r.app.scroll_to_now = false;
    let task = |id: &str, title: &str| crate::tasks::GTask { id: id.into(), list: "l1".into(), title: title.into(), due: Some(today() - Duration::days(3)), ..Default::default() };
    r.app.gtasks = vec![task("a", "Call the bank"), task("b", "חשבון")];
    r.app.rebuild_tasks();
    r.app.calendars.iter_mut().find(|c| c.id == "work").unwrap().name = "עבודה".into();
    let mut ev = event("work", "ארוחה", 0, 14 * 60, 60);
    ev.location = "קפה".into();
    ev.description = "להביא את המחברת\nמחר".into();
    ev.attendees = [("Sam Lee", 0), ("דנה", 1), ("אלכס", 2)].map(|(n, i)| Attendee { email: format!("g{i}@example.com"), name: Some(n.into()), status: "tentative".into(), organizer: i == 2, ..Default::default() }).to_vec();
    ev.recurring_event_id = Some("base".into());
    r.app.insert_local(ev.clone());
    r.settle();
    let is = |t: &str, what: &str| t.chars().eq(what.chars()) || t.chars().eq(what.chars().rev());
    let find = |r: &Rig, what: &str| r.texts().into_iter().rfind(|(t, _)| is(t, what)).unwrap_or_else(|| panic!("no {what}: {:?}", r.texts())).1;
    let left = |r: &Rig, what: &str| find(r, what).left();
    let same = |r: &Rig, a: &str, b: &str| assert!((left(r, a) - left(r, b)).abs() < 1.5, "{a} at {}, {b} at {}", left(r, a), left(r, b));
    // the lists of the sidebar
    let there = |what: &str| r.texts().into_iter().find(|(t, p)| is(t, what) && p.left() < 250.0).unwrap().1.left();
    assert!((there("חשבון") - there("Call the bank")).abs() < 1.5 && (there("עבודה") - there("Family")).abs() < 1.5);
    // the card
    r.app.actions.push(Action::Popup(ev.key(), egui::Rect::from_min_size(pos2(1000.0, 300.0), vec2(110.0, 40.0))));
    r.settle();
    r.shot("x-hebrew-card");
    same(&r, "דנה", "Sam Lee");
    let organizer = |r: &Rig| r.texts().into_iter().rfind(|(t, _)| t.contains("Organizer")).unwrap();
    assert!(organizer(&r).0.starts_with("אלכס") && (organizer(&r).1.left() - left(&r, "Sam Lee")).abs() < 1.5, "{:?}", organizer(&r));
    same(&r, "קפה", "3 guests");
    same(&r, "עבודה", "3 guests");
    same(&r, "ארוחה", "3 guests");
    // (lines that are read from the right end at the same place)
    let notes = r.texts().into_iter().rfind(|(t, _)| t.contains('\n') && crate::bidi::has_rtl(t)).unwrap().1;
    assert!((notes.left() - left(&r, "3 guests")).abs() < 1.5 && notes.width() < 200.0, "{notes:?}");
    // a click on the place (not beside it) opens the map
    crate::outside::noted();
    let place = find(&r, "קפה");
    r.click_at(place.right_center() + vec2(180.0, 0.0));
    assert!(crate::outside::noted().is_empty());
    r.click_at(place.center());
    assert_eq!(crate::outside::noted().len(), 1);
    // which ones?
    r.key(Key::Delete);
    r.settle();
    r.shot("x-hebrew-scope");
    same(&r, "ארוחה", "Delete repeating event");
    r.key(Key::Escape);
    // the month, and everything on a day
    r.key(Key::M);
    r.settle();
    r.shot("x-hebrew-month");
    assert!((left(&r, "ארוחה") - left(&r, "14:00")).abs() < 40.0);
    r.app.actions.push(Action::ShowDay(today(), egui::Rect::from_min_size(pos2(600.0, 300.0), vec2(100.0, 20.0))));
    r.settle();
    r.shot("x-hebrew-day");
    assert!((left(&r, "ארוחה") - left(&r, "14:00")).abs() < 40.0);
}

/// A click on the today widget or on a reminder: the day of that event is shown, and its card opens
/// beside it.
#[test]
fn an_event_from_outside_the_window() {
    use crate::app::Modal;
    use crate::handoff::{Wanted, want};
    // (a Wednesday)
    NOW.set(NaiveDate::from_ymd_opt(2026, 12, 23).unwrap().and_hms_opt(9, 0, 0));
    let mut r = clean(1250.0, 820.0, true);
    let all = [
        event("work", "Call", 0, 10 * 60, 60),
        event("work", "Late one", 0, 23 * 60 + 15, 40),
        event("work", "Early one", 1, 60, 30),
        event("family", "Far away", 40, 10 * 60, 60),
        event(ME, "Long trip", 40, 3, 0),
        event("work", "Long ago", -400, 15 * 60, 60),
    ];
    for e in &all {
        r.app.insert_local(e.clone());
    }
    let wanted = |e: &Event| Wanted { key: e.key(), day: e.start_date() };
    let shown = |r: &Rig, e: &Event| {
        let p = r.app.popup.as_ref().unwrap_or_else(|| panic!("no card for {}", e.title));
        assert!(p.key == e.key() && r.app.looking.is_none(), "{}", e.title);
        let (a, b) = r.app.visible_range();
        assert!((a..=b).contains(&e.start_date()), "{} in {a}..{b}", e.title);
        p.anchor
    };
    for view in [View::Week, View::Day, View::FourDays, View::Month, View::Schedule] {
        for e in &all {
            r.app.settings.view = view;
            r.app.go_to(today());
            r.app.scroll_to_now = true;
            r.settle();
            want(wanted(e));
            r.settle();
            let anchor = shown(&r, e);
            // (once in the card, once in the view)
            let names = r.all(&e.title);
            assert!(names.len() >= 2 && names.iter().any(|n| anchor.expand(2.0).contains(n.center())), "{} in {view:?}: {anchor:?}, {names:?}", e.title);
            // one after the other
            want(wanted(&all[0]));
            r.settle();
            shown(&r, &all[0]);
            r.key(Key::Escape);
            assert!(r.app.popup.is_none());
        }
    }
    // one that's nearly cut off comes into view
    r.app.settings.view = View::Week;
    for i in 0..70 {
        let e = event("work", &format!("At {i}"), 0, i * 20, 60);
        r.app.insert_local(e.clone());
        want(wanted(&e));
        r.settle();
        let anchor = shown(&r, &e);
        assert!(anchor.height() > 40.0, "{i}: {anchor:?}");
        r.key(Key::Escape);
    }
    // what isn't drawn: its card opens in the middle
    let middle = |r: &mut Rig, e: &Event| {
        want(wanted(e));
        r.settle();
        assert!(r.app.popup.is_none());
        std::thread::sleep(std::time::Duration::from_millis(420));
        r.settle();
        shown(r, e);
        let card = r.all(&e.title).pop().unwrap();
        assert!(card.left() > 300.0 && card.right() < 900.0 && card.top() > 150.0 && card.bottom() < 600.0, "{card:?}");
        r.key(Key::Escape);
    };
    r.app.settings.view = View::Year;
    middle(&mut r, &all[0]);
    r.app.settings.view = View::Month;
    let many: Vec<_> = (0..9).map(|i| event("work", &format!("Number {i}"), 1, 8 * 60 + i * 60, 30)).collect();
    for e in &many {
        r.app.insert_local(e.clone());
    }
    assert!(!r.has("Number 8"));
    middle(&mut r, &many[8]);
    r.app.settings.view = View::Week;
    r.app.settings.show_weekends = false;
    let saturday = event("work", "On a Saturday", 3, 10 * 60, 60);
    r.app.insert_local(saturday.clone());
    middle(&mut r, &saturday);
    // a task that's only known by its name (it can have got another id since)
    r.app.gtasks = vec![crate::tasks::GTask { id: "a".into(), list: "l1".into(), title: "Call the bank | today".into(), due: Some(today()), ..Default::default() }];
    r.app.rebuild_tasks();
    want(Wanted::task("Call the bank | today", today()));
    r.settle();
    assert_eq!(r.app.popup.as_ref().unwrap().key.1, "t|l1|a");
    // dialogs with nothing typed in them make room
    for m in [Modal::Settings, Modal::Help, Modal::Holidays] {
        r.app.modal = Some(m);
        r.settle();
        want(wanted(&all[0]));
        r.settle();
        assert!(r.app.modal.is_none());
        shown(&r, &all[0]);
    }
    r.key(Key::E);
    r.settle();
    want(wanted(&all[3]));
    r.settle();
    assert!(r.app.editor.is_none());
    shown(&r, &all[3]);
    // what's being written stays
    r.key(Key::E);
    r.typing(" and back");
    want(wanted(&all[0]));
    r.settle();
    assert!(r.app.editor.as_ref().is_some_and(|e| e.title == "Far away and back") && r.app.looking.is_none());
    assert!(r.has("Close what's open here first to see that event."));
    r.key(Key::Escape);
    r.key(Key::Escape);
    r.app.toast = None;
    r.app.go_to(today());
    r.settle();
    r.key(Key::C);
    r.typing("Lunch");
    want(wanted(&all[3]));
    r.settle();
    assert!(r.app.quick_typed() && r.app.cursor == today());
    r.key(Key::Escape);
    r.key(Key::Escape);
    // it isn't here (yet), and meanwhile they do something else: nothing opens over that later
    let later = event("work", "New one", 0, 12 * 60, 30);
    want(wanted(&later));
    r.settle();
    assert!(r.app.looking.is_some() && r.app.popup.is_none());
    r.app.actions.push(crate::app::Action::Popup(all[0].key(), egui::Rect::from_min_size(pos2(600.0, 300.0), vec2(100.0, 20.0))));
    r.settle();
    r.app.insert_local(later.clone());
    r.settle();
    shown(&r, &all[0]);
    r.key(Key::Escape);
    want(wanted(&later));
    r.settle();
    shown(&r, &later);
}

/// The first start: how to get an OAuth client, then signing in.
#[test]
fn the_first_start() {
    use crate::app::AuthState;
    for (w, h, dark) in [(1250.0, 820.0, true), (640.0, 480.0, false)] {
        let mut r = clean(w, h, dark);
        (r.app.auth, r.app.client) = (AuthState::NoClient, None);
        r.settle();
        r.shot(&format!("x-setup-{w}"));
        // (it scrolls in a small window)
        r.move_to(pos2(w / 2.0, h / 2.0));
        r.wheel(-2000.0);
        r.shot(&format!("x-setup2-{w}"));
        crate::outside::noted();
        r.click("Open folder");
        r.click("Open Google Cloud Console");
        assert_eq!(crate::outside::noted(), [crate::config::data_dir().to_string_lossy().into_owned(), "https://console.cloud.google.com/apis/credentials".into()]);
        r.click("Continue");
        assert!(r.has("No client_secret*.json found in that folder yet."));
        let file = crate::config::data_dir().join("client_secret_1.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"installed":{"client_id":"a","client_secret":"b"}}"#).unwrap();
        r.app.toast = None;
        r.click("Continue");
        assert!(r.has("Sign in with Google") && matches!(r.app.auth, AuthState::SignedOut));
        r.shot(&format!("x-signin-{w}"));
        std::fs::remove_file(&file).unwrap();
    }
}

/// Esc closes an empty quick card at once; with something typed, the first one only leaves the
/// text box.
#[test]
fn esc_closes_the_quick_card() {
    let mut r = clean(1250.0, 820.0, true);
    for (text, presses) in [("", 1), ("Lunch", 2)] {
        for task in [false, true] {
            r.click_at(pos2(800.0, 600.0));
            assert!(r.app.quick.is_some());
            r.typing(text);
            if task {
                r.click("Task");
            }
            let mut n = 0;
            while r.app.quick.is_some() && n < 5 {
                r.key(Key::Escape);
                n += 1;
            }
            assert!(n <= presses, "{text:?} task {task}: {n}");
        }
    }
}

// ---------------------------------------------------------------------------
// What's done in the views, and what Google gets then

/// The whole week from 0:00 to 24:00, with changes going to a pretend Google.
fn week(events: Vec<(&str, Value)>) -> Twin {
    let mut t = Twin::new(1250.0, 980.0, events);
    t.r.app.settings.hour_height = 32.0;
    t.r.settle();
    t.same("at first");
    t
}

/// That day of the week on screen.
fn day(t: &Twin, i: usize) -> NaiveDate {
    t.r.app.visible_days()[i]
}

/// The day `i` of this week, before there's anything on screen.
fn in_week(i: i64) -> NaiveDate {
    week_start(today(), false) + Duration::days(i)
}

/// Where that time is on one of the days on screen.
fn spot(t: &Twin, i: usize, minute: i64) -> Pos2 {
    let x = |i: usize| t.r.find(&day(t, i).format("%a").to_string().to_uppercase()).center().x;
    let left = x(0) - (x(1) - x(0)) / 2.0;
    let hour = |(s, r): &(String, egui::Rect)| Some((s.strip_suffix(":00")?.parse::<i64>().ok().filter(|_| r.right() < left)?, r.center().y));
    let (h, y) = t.r.texts().iter().find_map(hour).unwrap();
    pos2(x(i) - 20.0, y + (minute - h * 60) as f32 * t.r.app.settings.hour_height / 60.0)
}

/// The way `Twin` writes events with a time.
fn timed(cal: &str, title: &str, d: NaiveDate, from: &str, to: &str) -> String {
    format!("{cal}: {title} {d} {from} – {d} {to}")
}

fn whole_day(cal: &str, title: &str, a: NaiveDate, days: i64) -> String {
    format!("{cal}: {title} {a} – {}", a + Duration::days(days))
}

#[test]
fn new_events_in_the_hours() {
    let mut t = week(vec![]);
    let (d2, d3) = (day(&t, 2), day(&t, 3));
    // a click, a title, Enter
    t.r.click_at(spot(&t, 2, 610));
    t.r.typing("Lunch");
    t.r.key(Key::Enter);
    assert_eq!(t.there(), [timed(ME, "Lunch", d2, "10:00", "11:00")]);
    t.same("new");
    t.r.ctrl(Key::Z);
    assert_eq!((t.there().len(), t.said().as_str()), (0, "Event removed again"));
    t.same("undone");
    // dragged over, also upwards; in another calendar
    for (a, b) in [(541, 655), (659, 542)] {
        let (a, b) = (spot(&t, 3, a), spot(&t, 3, b));
        t.r.drag(a, b);
        t.r.typing("Swim");
        t.r.click("Alex Doe");
        t.r.click("Family");
        t.r.click("Save");
        assert_eq!(t.there(), [timed("family", "Swim", d3, "09:00", "11:00")]);
        t.same("dragged");
        t.r.click("Undo");
        assert!(t.there().is_empty());
    }
    // the draft is moved and stretched before it's saved
    t.r.click_at(spot(&t, 2, 600));
    t.r.typing("Call");
    let (a, b) = (spot(&t, 2, 630), spot(&t, 3, 750));
    t.r.drag(a, b);
    let (a, b) = (spot(&t, 3, 778), spot(&t, 3, 840));
    t.r.drag(a, b);
    t.r.key(Key::Enter);
    assert_eq!(t.there(), [timed(ME, "Call", d3, "12:00", "14:00")]);
    // the first click elsewhere closes the card, and Undo opens it again
    t.r.click_at(spot(&t, 4, 600));
    t.r.typing("Draft");
    t.r.click_at(spot(&t, 1, 1200));
    assert!(t.r.app.quick.is_none() && t.there().len() == 1);
    t.r.click("Undo");
    assert_eq!(t.r.app.quick.as_ref().unwrap().ed.title, "Draft");
    t.r.click("More options");
    assert!(t.r.app.quick.is_none() && t.r.app.editor.as_ref().is_some_and(|e| e.title == "Draft"));
    t.r.click("Save");
    assert!(t.there().contains(&timed(ME, "Draft", day(&t, 4), "10:00", "11:00")));
    t.same("from the editor");
}

#[test]
fn another_day_and_time_in_the_quick_card() {
    let mut t = week(vec![]);
    t.r.click_at(spot(&t, 2, 600));
    t.r.typing("Lunch");
    // the day's name opens a small month
    let d = day(&t, 2);
    t.r.click(&day_label(d));
    let other = if d.day() > 15 { d - Duration::days(14) } else { d + Duration::days(14) };
    // (the days around the month are there as well)
    let n = t.r.all(&other.day().to_string());
    let small = t.r.all(&other.format("%B %Y").to_string()).pop().unwrap();
    let p = n.iter().filter(|r| r.top() > small.bottom() && r.left() > small.left() - 120.0 && r.right() < small.right() + 120.0).map(|r| r.center());
    let p = p.min_by_key(|p| if other.day() < 15 { p.y as i32 } else { -p.y as i32 }).unwrap();
    t.r.click_at(p);
    assert_eq!(t.r.app.quick.as_ref().unwrap().ed.sd, other);
    assert!(t.r.app.visible_days().contains(&other), "the view goes along");
    // times can be typed
    t.r.click("10:00");
    t.r.ctrl(Key::A);
    t.r.typing("9:05");
    t.r.key(Key::Enter);
    let ed = |t: &Twin| t.r.app.quick.as_ref().map(|q| (q.ed.sm, q.ed.em)).unwrap();
    assert_eq!(ed(&t), (545, 605), "it takes as long as before");
    t.r.click("10:05");
    t.r.ctrl(Key::A);
    t.r.typing("9:50");
    t.r.key(Key::Enter);
    assert_eq!(ed(&t), (545, 590));
    t.r.click("Save");
    assert_eq!(t.there(), [timed(ME, "Lunch", other, "09:05", "09:50")]);
    t.same("typed");
}

#[test]
fn moving_and_stretching() {
    let (d2, d3) = (in_week(2), in_week(3));
    let mut t = week(vec![("work", single("gym00", "Gym", d2, 605, 60)), ("holidays", single("sun00", "Sunset", d3, 960, 60))]);
    let gym = |d: NaiveDate, a: &str, b: &str| timed("work", "Gym", d, a, b);
    let go = |t: &mut Twin, from: Pos2, to: Pos2, want: String| {
        t.r.drag(from, to);
        assert!(t.there().contains(&want), "{want}: {:?}", t.there());
        t.same(&want);
    };
    // to another day at the same time (10:05 stays 10:05), and to another time
    let (a, b) = (spot(&t, 2, 630), spot(&t, 3, 632));
    go(&mut t, a, b, gym(d3, "10:05", "11:05"));
    let (a, b) = (spot(&t, 3, 630), spot(&t, 3, 750));
    go(&mut t, a, b, gym(d3, "12:00", "13:00"));
    // by its lower and its upper edge
    let (a, b) = (spot(&t, 3, 778), spot(&t, 3, 840));
    go(&mut t, a, b, gym(d3, "12:00", "14:00"));
    let (a, b) = (spot(&t, 3, 723), spot(&t, 3, 660));
    go(&mut t, a, b, gym(d3, "11:00", "14:00"));
    // Esc while dragging: nothing happens
    let (a, b) = (spot(&t, 3, 750), spot(&t, 1, 400));
    t.r.drag_hold(a, b);
    t.r.key(Key::Escape);
    t.r.release();
    assert!(t.there().contains(&gym(d3, "11:00", "14:00")) && t.r.app.popup.is_none());
    // to the whole day, and back into the hours
    let up = pos2(spot(&t, 4, 0).x, t.r.find("GMT").center().y);
    let from = spot(&t, 3, 750);
    let want = whole_day("work", "Gym", in_week(4), 1);
    go(&mut t, from, up, want);
    let (from, to) = (t.r.find("Gym").center(), spot(&t, 1, 480));
    go(&mut t, from, to, gym(in_week(1), "08:00", "09:00"));
    // all of that can be taken back
    for _ in 0..6 {
        t.r.ctrl(Key::Z);
        t.same("undo");
    }
    assert!(t.there().contains(&gym(d2, "10:05", "11:05")));
    // not in a calendar that's only for reading
    let (a, b) = (spot(&t, 3, 990), spot(&t, 3, 1100));
    t.r.drag(a, b);
    assert!(t.there().contains(&timed("holidays", "Sunset", d3, "16:00", "17:00")) && t.r.app.sent.len() == 12);
}

/// Near the edge the hours scroll along with what's dragged.
#[test]
fn dragging_scrolls_the_hours() {
    let mut t = Twin::new(1250.0, 620.0, vec![("work", single("gym00", "Gym", in_week(3), 600, 60))]);
    t.r.app.settings.hour_height = 60.0;
    t.r.app.scroll_to_now = false;
    t.r.settle();
    t.r.move_to(pos2(800.0, 400.0));
    t.r.wheel(5000.0);
    t.r.wheel(-300.0);
    let from = t.r.find("Gym").center();
    let was = t.r.app.grid_offset;
    t.r.drag_hold(from, pos2(from.x, 612.0));
    t.r.frames(60);
    assert!(t.r.app.grid_offset > was + 100.0, "{} {was}", t.r.app.grid_offset);
    t.r.frames(120);
    t.r.release();
    let e = t.r.app.events_between(in_week(3), in_week(3))[0].clone();
    assert!(minute_of_day(&e.start) > 18 * 60, "{}", e.start);
    t.same("far down");
}

#[test]
fn all_day_events_in_the_strip() {
    let mut events: Vec<(&str, Value)> = vec![];
    for i in 0..6 {
        events.push(("work", single(&format!("day0{i}"), &format!("Day {i}"), in_week(2), 0, 0)));
    }
    let mut t = week(events);
    // the first few rows, and how many more there are
    assert!(t.r.has("Day 0") && !t.r.has("Day 5"));
    t.r.click(" more");
    assert!(t.r.app.strip_open && t.r.has("Day 5"));
    t.r.click_at(pos2(t.r.find("GMT").center().x, t.r.find("Day 5").center().y));
    // (the arrow under the time zone closes them again)
    if t.r.app.strip_open {
        t.r.app.strip_open = false;
        t.r.settle();
    }
    assert!(!t.r.has("Day 5"));
    // to another day
    let (from, to) = (t.r.find("Day 0").center(), pos2(spot(&t, 5, 0).x, t.r.find("Day 0").center().y));
    t.r.drag(from, to);
    assert!(t.there().contains(&whole_day("work", "Day 0", day(&t, 5), 1)), "{:?}", t.there());
    t.same("moved");
    // over several empty days: something new on all of them
    let y = t.r.find("Day 1").center().y;
    let (a, b) = (pos2(spot(&t, 3, 0).x, y), pos2(spot(&t, 4, 0).x, y));
    t.r.drag(a, b);
    t.r.typing("Fair");
    t.r.key(Key::Enter);
    assert!(t.there().contains(&(whole_day(ME, "Fair", day(&t, 3), 2) + " |  free")), "{:?}", t.there());
    t.same("new");
}

/// The list of a day is as long as it has to be, if the window is high enough.
#[test]
fn a_long_day_list() {
    for (h, n) in [(860.0, 30), (500.0, 30), (860.0, 60)] {
        let d = in_week(2);
        let events = (0..n).map(|i| ("work", single(&format!("call{i}"), &format!("Call {i}."), d, 420 + i * 10, 10))).collect();
        let mut t = Twin::new(1250.0, h, events);
        t.r.key(Key::M);
        t.r.click(" more");
        let card = t.r.ctx.memory(|m| m.area_rect(egui::Id::unique("day_list"))).unwrap();
        assert!(egui::Rect::from_min_size(Pos2::ZERO, t.r.size).shrink(9.0).contains_rect(card), "{h} {n}: {card:?}");
        t.r.shot(&format!("x-day-list-{h}-{n}"));
        let all = 84.0 + 24.0 * n as f32;
        assert!((card.height() - all.min(h - 20.0)).abs() < 22.0, "{h} {n}: {card:?}, {all}");
        assert_eq!(t.r.has(&format!("Call {}.", n - 1)), all < h - 20.0);
    }
}

#[test]
fn month_view() {
    let d = in_week(2);
    let mut events: Vec<(&str, Value)> = (0..9).map(|i| ("work", single(&format!("call{i}"), &format!("Call {i}"), d, 480 + i * 60, 30))).collect();
    events.push(("family", single("trip0", "Trip", in_week(4), 0, 0)));
    let mut t = Twin::new(1250.0, 820.0, events);
    t.r.key(Key::M);
    assert!(t.r.app.settings.view == View::Month);
    // the day's list
    assert!(!t.r.has("Call 8"));
    t.r.click(" more");
    assert!(t.r.app.day_list.is_some() && t.r.has("Call 8"));
    let card = |t: &Twin| t.r.ctx.memory(|m| m.area_rect(egui::Id::unique("day_list"))).unwrap();
    assert!(card(&t).height() < 330.0);
    t.r.click("Call 8");
    assert!(t.r.app.popup.is_some() && t.r.app.day_list.is_some());
    t.r.key(Key::Delete);
    assert_eq!(t.there().len(), 9);
    t.same("deleted from the list");
    assert!(t.r.app.day_list.is_some());
    // from the list to another day of the month
    let trip = t.r.find("Trip").center();
    let call = t.r.find("Call 7").center();
    t.r.drag(call, trip + vec2(0.0, 30.0));
    assert!(t.r.app.day_list.is_none());
    assert!(t.there().contains(&timed("work", "Call 7", in_week(4), "15:00", "15:30")), "{:?}", t.there());
    t.same("dragged from the list");
    // a chip, by whole days
    let from = t.r.find("Trip").center();
    let to = t.r.find("Call 0").center();
    t.r.drag(from, to);
    assert!(t.there().contains(&whole_day("family", "Trip", d, 1)));
    // over several days, and from the menu of an empty one
    let empty = |t: &Twin, d: NaiveDate| {
        let label = if d.day() == 1 { d.format("%b %-d").to_string() } else { d.day().to_string() };
        // (the small month on the left has the same numbers)
        let r = t.r.all(&label).into_iter().filter(|r| r.left() > 300.0).max_by_key(|r| if d.month() == t.r.app.cursor.month() { 0 } else { r.top() as i32 }).unwrap();
        pos2(r.center().x, r.bottom() + 60.0)
    };
    let far = month_start(ym_of(today())) + Duration::days(if today().day() > 15 { 7 } else { 21 });
    let far = week_start(far, false) + Duration::days(1);
    let (a, b) = (empty(&t, far), empty(&t, far + Duration::days(2)));
    t.r.drag(a, b);
    t.r.typing("Fair");
    t.r.key(Key::Enter);
    assert!(t.there().contains(&(whole_day(ME, "Fair", far, 3) + " |  free")), "{far} {:?}", t.there());
    let p = empty(&t, far + Duration::days(4));
    t.r.right_click_at(p);
    t.r.click("New event");
    t.r.typing("Menu");
    t.r.key(Key::Enter);
    assert!(t.there().contains(&(whole_day(ME, "Menu", far + Duration::days(4), 1) + " |  free")), "{:?}", t.there());
    t.same("from the menu");
    // the wheel goes to the next month
    let was = t.r.app.cursor;
    t.r.move_to(pos2(700.0, 500.0));
    t.r.wheel(-120.0);
    assert_eq!(ym_of(t.r.app.cursor), next_ym(ym_of(was)));
}

#[test]
fn schedule_goes_on() {
    let mut t = Twin::new(1250.0, 820.0, vec![(ME, single("soon0", "Soon", today() + Duration::days(3), 600, 60)), (ME, single("later", "Later", today() + Duration::days(80), 600, 60))]);
    t.r.key(Key::A);
    assert!(t.r.has("Nothing planned today") && t.r.has("Soon") && !t.r.has("Later"));
    t.r.click("Show later events");
    assert!(t.r.has("Later"));
}

#[test]
fn searching() {
    let at = |n: i64| today() + Duration::days(n);
    let mut t = Twin::new(1250.0, 820.0, vec![("work", single("old00", "Budget old", at(-9), 600, 60)), ("work", single("next0", "Budget next", at(4), 600, 60)), (ME, single("other", "Lunch", at(2), 600, 60))]);
    t.r.key(Key::Slash);
    t.r.typing("budget");
    t.r.key(Key::Enter);
    assert!(t.r.has("2 results") && !t.r.has("Lunch"));
    let y = |t: &Twin, s: &str| t.r.find(s).top();
    assert!(y(&t, "Upcoming") < y(&t, "Budget next") && y(&t, "Budget next") < y(&t, "Past") && y(&t, "Past") < y(&t, "Budget old"), "what's next comes first");
    // what's deleted isn't there any more
    t.r.click("Budget old");
    t.r.key(Key::Delete);
    assert!(t.r.has("1 result ") && !t.r.has("Budget old"));
    t.same("deleted in the results");
    t.r.key(Key::Escape);
    t.r.key(Key::Escape);
    assert!(!t.r.app.search.open);
}

#[test]
fn going_to_a_date() {
    let mut t = Twin::new(1250.0, 820.0, vec![]);
    let y = today().year();
    for (text, d) in [("25/12", NaiveDate::from_ymd_opt(y, 12, 25).unwrap()), ("+3 weeks", today() + Duration::days(21)), ("tomorrow", today() + Duration::days(1))] {
        let view = t.r.app.settings.view;
        t.r.key(Key::G);
        t.r.typing(text);
        t.r.key(Key::Enter);
        assert!(t.r.app.modal.is_none(), "{text}");
        assert_eq!((t.r.app.cursor.month(), t.r.app.cursor.day()), (d.month(), d.day()), "{text}");
        assert!(t.r.app.settings.view == view);
    }
    t.r.key(Key::G);
    t.r.typing("not a day");
    t.r.key(Key::Enter);
    assert!(t.r.app.modal.is_some(), "it stays open");
}

/// Answers which ones a change is about: with the mouse, or with the keyboard.
#[test]
fn series_ask_which_ones() {
    // Tuesdays, since three weeks ago
    let first = in_week(2) - Duration::days(21);
    let start = || vec![("work", repeating("team0", "Team", first, 600, 60, &["RRULE:FREQ=WEEKLY;COUNT=9;BYDAY=TU"]))];
    let on = |t: &Twin, wd: Weekday| t.g.shown(first - Duration::days(9), first + Duration::days(99)).iter().filter(|e| e.start_date().weekday() == wd).count();
    for (choice, moved) in [("Only this event", 1), ("This event and future events", 6), ("All events", 9)] {
        let mut t = week(start());
        let (a, b) = (spot(&t, 2, 630), spot(&t, 3, 630));
        t.r.drag(a, b);
        assert!(t.r.app.scope.is_some() && t.there().len() == 9);
        t.r.click(choice);
        t.r.click("OK");
        assert_eq!((on(&t, Weekday::Tue), on(&t, Weekday::Wed)), (9 - moved, moved), "{choice}");
        t.same(choice);
        t.r.ctrl(Key::Z);
        assert_eq!(on(&t, Weekday::Tue), 9, "{choice}");
        t.same("undone");
        // deleting asks as well
        t.r.click("Team");
        t.r.key(Key::Delete);
        t.r.click(choice);
        t.r.key(Key::Enter);
        assert_eq!(on(&t, Weekday::Tue), 9 - moved, "{choice}");
        t.same("deleted");
    }
    // Esc: nothing happens
    let mut t = week(start());
    let (a, b) = (spot(&t, 2, 630), spot(&t, 3, 630));
    t.r.drag(a, b);
    t.r.key(Key::Escape);
    assert!(t.r.app.scope.is_none() && on(&t, Weekday::Tue) == 9);
    t.same("cancelled");
}

/// How a series repeats, changed in the editor.
#[test]
fn another_repeat() {
    let first = in_week(2) - Duration::days(14);
    let mut t = week(vec![("work", repeating("team0", "Team", first, 600, 60, &["RRULE:FREQ=WEEKLY"]))]);
    let p = t.r.find("Team").center();
    t.r.click_at(p);
    t.r.key(Key::E);
    assert!(t.r.app.editor.as_ref().is_some_and(|e| !e.custom), "weekly on the day it starts is one of the usual ones");
    assert!(t.r.has("Weekly on Tuesday"));
    t.r.click("Weekly on Tuesday");
    t.r.click("Every weekday (Monday to Friday)");
    t.r.click("Save");
    let d = t.r.app.scope.as_ref().unwrap();
    assert_eq!(d.allow, [Scope::Following, Scope::All], "not just one of them");
    t.r.click("All events");
    t.r.click("OK");
    t.same("every weekday");
    let n = t.r.app.events_between(in_week(0), in_week(6)).len();
    assert_eq!(n, 5);
    t.r.ctrl(Key::Z);
    t.same("undone");
    assert_eq!(t.r.app.events_between(in_week(0), in_week(6)).len(), 1);
}

#[test]
fn invitations() {
    let mut party = single("party", "Party", in_week(3), 600, 90);
    party["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "needsAction" }, { "email": "eve@example.com", "responseStatus": "accepted" }, { "email": "dan@example.com", "responseStatus": "tentative" }]);
    party["organizer"] = json!({ "email": "eve@example.com" });
    let mut t = week(vec![("work", party)]);
    t.r.click("Party");
    assert!(t.r.has("3 guests") && t.r.has("1 yes · 1 maybe · 1 awaiting"), "{:?}", t.r.texts().iter().map(|x| &x.0).collect::<Vec<_>>());
    t.r.click("Yes");
    assert!(t.there()[0].contains(&format!("{ME} accepted")), "{:?}", t.there());
    t.same("yes");
    t.r.ctrl(Key::Z);
    assert!(t.there()[0].contains(&format!("{ME} needsAction")));
    t.same("undone");
}

/// Nothing in the top bar covers anything else, however narrow the window is.
#[test]
fn the_top_bar_has_room() {
    for view in [View::Day, View::Week, View::Month, View::Year, View::Schedule, View::FourDays] {
        for w in [640.0, 700.0, 780.0, 860.0, 960.0, 1100.0, 1250.0, 1700.0] {
            for sidebar in [true, false] {
                let mut r = clean(w, 520.0, true);
                r.app.settings.view = view;
                r.app.settings.sidebar = sidebar;
                r.app.cursor = NaiveDate::from_ymd_opt(2026, 9, 30).unwrap(); // (a long month name)
                r.settle();
                let bar: Vec<_> = r.texts().into_iter().filter(|(t, b)| b.bottom() < 60.0 && !t.trim().is_empty()).collect();
                assert!(bar.len() > 4, "{bar:?}");
                for (i, a) in bar.iter().enumerate() {
                    assert!(a.1.right() <= w && a.1.left() >= 0.0, "{w}: {a:?}");
                    for b in &bar[i + 1..] {
                        assert!(!a.1.shrink(1.0).intersects(b.1.shrink(1.0)), "{w} {sidebar}: {a:?} covers {b:?}");
                    }
                }
            }
        }
    }
}

/// The calendars' own menu: name, color, default notifications, and taking one off the list.
#[test]
fn the_menu_of_a_calendar() {
    let mut r = clean(1250.0, 820.0, true);
    let menu = |r: &mut Rig, name: &str| {
        let p = r.find(name).center();
        r.right_click_at(p);
    };
    menu(&mut r, "Work");
    r.click("Rename…");
    r.ctrl(Key::A);
    r.typing("עבודה");
    r.key(Key::Enter);
    assert!(r.app.modal.is_none() && r.app.cal("work").unwrap().name == "עבודה");
    r.ctrl(Key::Z);
    assert_eq!(r.app.cal("work").unwrap().name, "Work");
    menu(&mut r, "Work");
    r.click("Default notifications…");
    r.click("Add notification");
    r.click("Save");
    assert_eq!(r.app.cal("work").unwrap().default_reminders.len(), 1);
    menu(&mut r, "Work");
    r.click("Display this only");
    assert!(!r.app.cal_visible(&r.app.cal("family").unwrap().clone()) && r.app.cal_visible(&r.app.cal("work").unwrap().clone()));
    menu(&mut r, "Work");
    r.click("Show all calendars");
    assert!(r.app.cal_visible(&r.app.cal("family").unwrap().clone()));
    // your own can be deleted (it asks), others only leave the list
    menu(&mut r, "Family");
    r.click("Remove from the list");
    assert!(r.app.cal("family").is_none() && r.app.toast.as_ref().unwrap().msg == "Calendar removed");
    r.ctrl(Key::Z);
    assert!(r.app.cal("family").is_some());
    menu(&mut r, "Work");
    r.click("Delete…");
    assert!(r.has("Delete this calendar?") && r.app.cal("work").is_some());
    r.click("Cancel");
    assert!(r.app.cal("work").is_some() && r.app.modal.is_none());
    menu(&mut r, "Work");
    r.click("Delete…");
    r.click("Delete");
    assert!(r.app.cal("work").is_none());
}

#[test]
fn keyboard_shortcuts() {
    let mut t = week(vec![("work", single("gym00", "Gym", in_week(3), 600, 60))]);
    let r = &mut t.r;
    for (keys, view) in [([Key::D, Key::Num1], View::Day), ([Key::M, Key::Num3], View::Month), ([Key::X, Key::Num4], View::FourDays), ([Key::A, Key::Num5], View::Schedule), ([Key::Y, Key::Num6], View::Year), ([Key::W, Key::Num2], View::Week)] {
        for k in keys {
            r.app.settings.view = if view == View::Day { View::Week } else { View::Day };
            r.key(k);
            assert!(r.app.settings.view == view, "{k:?}");
        }
    }
    // with a Hebrew keyboard W types ' and / types a dot
    r.key(Key::M);
    r.hebrew_key(Key::Quote, Key::W);
    assert!(r.app.settings.view == View::Week);
    r.hebrew_key(Key::Period, Key::Slash);
    assert!(r.app.search.open);
    r.key(Key::Escape);
    r.key(Key::Escape);
    assert!(!r.app.search.open);
    r.ctrl(Key::F);
    assert!(r.app.search.open);
    r.typing("gym");
    assert_eq!(r.app.search.query, "gym");
    r.key(Key::Escape);
    r.key(Key::Escape);
    // next, previous, today
    let was = r.app.cursor;
    for (k, days) in [(Key::J, 7), (Key::N, 14), (Key::ArrowRight, 21), (Key::K, 14), (Key::P, 7), (Key::ArrowLeft, 0), (Key::ArrowLeft, -7), (Key::T, 0)] {
        r.key(k);
        assert_eq!((r.app.cursor - was).num_days(), days, "{k:?}");
    }
    // windows
    for (k, title) in [(Key::S, "Settings"), (Key::Questionmark, "Keyboard shortcuts"), (Key::G, "Go to date"), (Key::L, "Plan my days")] {
        r.key(k);
        assert!(r.app.modal.is_some() && r.has(title), "{k:?}");
        r.key(Key::Escape);
        assert!(r.app.modal.is_none(), "{k:?}");
    }
    r.key(Key::C);
    assert!(r.app.quick.is_some());
    r.key(Key::Escape);
    assert!(r.app.quick.is_none());
    // the open event
    r.click("Gym");
    r.key(Key::E);
    assert!(r.app.editor.is_some());
    r.key(Key::Escape);
    assert!(r.app.editor.is_none());
    r.click("Gym");
    r.key(Key::Backspace);
    assert!(!r.has("Gym"));
    r.ctrl(Key::Z);
    assert!(r.has("Gym"));
}

#[test]
fn calendars_come_and_go() {
    let mut r = clean(1250.0, 980.0, true);
    let plus = |r: &mut Rig, text: &str| {
        let y = r.find("Other calendars").center().y;
        let p = r.all(crate::theme::icon::ADD).into_iter().map(|b| b.center()).find(|p| (p.y - y).abs() < 10.0).unwrap();
        r.click_at(p);
        r.click(text);
    };
    // typed right away, and Enter
    plus(&mut r, "Create a new calendar…");
    r.typing("Garden");
    r.key(Key::Enter);
    assert!(r.app.modal.is_none() && r.has("Garden") && r.has("Calendar created"));
    // one that's there already
    plus(&mut r, "Subscribe to a calendar…");
    r.typing("family");
    r.key(Key::Enter);
    assert!(r.app.modal.is_some(), "that's no address");
    r.ctrl(Key::A);
    r.typing("eve@example.com");
    r.key(Key::Enter);
    assert!(r.app.modal.is_none());
    // holidays
    plus(&mut r, "Holiday calendars…");
    let there = |r: &Rig| r.app.calendars.iter().filter(|c| c.id.contains("holiday@")).count();
    let first = r.all("Add").into_iter().map(|b| b.center()).min_by_key(|p| p.y as i32).unwrap();
    r.click_at(first);
    assert_eq!(there(&r), 1);
    r.click("Remove");
    assert_eq!(there(&r), 0);
    r.click("Done");
    r.ctrl(Key::Z);
    assert_eq!(there(&r), 1, "it's back");
    r.ctrl(Key::Z);
    assert_eq!(there(&r), 0);
}

#[test]
fn labels_are_kept() {
    let mut r = clean(1250.0, 980.0, true);
    let gym = event("work", "Gym", 0, 600, 60);
    r.app.insert_local(gym);
    r.settle();
    let p = r.find("Gym").center();
    r.right_click_at(p);
    r.click(crate::theme::icon::EDIT);
    assert!(r.app.modal.is_some());
    let n = r.app.settings.labels.len();
    r.click("Add label");
    r.typing("Sport");
    // closed any which way, it's kept
    while r.app.modal.is_some() {
        r.key(Key::Escape);
    }
    assert!(r.app.settings.labels.len() == n + 1 && r.app.settings.labels.iter().any(|l| l.name == "Sport"), "{:?}", r.app.settings.labels.iter().map(|l| &l.name).collect::<Vec<_>>());
    // an empty one isn't
    let p = r.find("Gym").center();
    r.right_click_at(p);
    r.click(crate::theme::icon::EDIT);
    r.click("Add label");
    r.click("Done");
    assert_eq!(r.app.settings.labels.len(), n + 1);
}

/// Times, whole days and guests in the editor.
#[test]
fn the_editor() {
    let d = in_week(3);
    let mut t = week(vec![("work", single("gym00", "Gym", d, 600, 60))]);
    let open = |t: &mut Twin| {
        t.r.click("Gym");
        t.r.key(Key::E);
        assert!(t.r.app.editor.is_some());
    };
    // typed: any minute, and it takes as long as before
    open(&mut t);
    t.r.click("10:00");
    t.r.ctrl(Key::A);
    t.r.typing("10:05");
    t.r.key(Key::Tab);
    t.r.click("Save");
    assert_eq!(t.there(), [timed("work", "Gym", d, "10:05", "11:05")]);
    t.same("typed");
    // an end before the start is on the next day
    open(&mut t);
    t.r.click("11:05");
    t.r.ctrl(Key::A);
    t.r.typing("1:30");
    t.r.key(Key::Enter);
    t.r.click("Save");
    assert_eq!(t.there(), [format!("work: Gym {d} 10:05 – {} 01:30", d + Duration::days(1))]);
    t.same("past midnight");
    t.r.ctrl(Key::Z);
    // all day, and back: the times are what they were
    open(&mut t);
    t.r.click("All day");
    t.r.click("Save");
    assert_eq!(t.there(), [whole_day("work", "Gym", d, 1)]);
    t.r.ctrl(Key::Z);
    open(&mut t);
    t.r.click("All day");
    t.r.click("All day");
    t.r.click("Save");
    assert_eq!(t.there(), [timed("work", "Gym", d, "10:05", "11:05")]);
    assert!(t.r.app.sent.len() == 5, "nothing was changed: nothing is sent, {}", t.r.app.sent.len());
    // a guest who was typed but not added yet
    open(&mut t);
    t.r.click("Add guests (email)");
    t.r.typing("eve");
    t.r.click("Save");
    assert!(t.r.app.editor.as_ref().is_some_and(|e| e.error.is_some()), "that's no address");
    t.r.click("eve");
    t.r.ctrl(Key::A);
    t.r.typing("eve@example.com");
    t.r.click("Save");
    assert!(t.r.app.editor.is_none() && t.there()[0].contains("eve@example.com"), "{:?}", t.there());
    t.same("a guest");
    // Esc: what was typed can be brought back
    open(&mut t);
    t.r.click("Gym");
    t.r.ctrl(Key::A);
    t.r.typing("Swim");
    t.r.key(Key::Escape);
    assert!(t.r.app.editor.is_some());
    t.r.key(Key::Escape);
    assert!(t.r.app.editor.is_none() && t.said() == "Changes not saved");
    t.r.click("Undo");
    assert_eq!(t.r.app.editor.as_ref().unwrap().title, "Swim");
    t.r.ctrl(Key::S);
    assert!(t.there()[0].starts_with("work: Swim"), "{:?} {:?} {}", t.there(), t.r.app.editor.as_ref().map(|e| (&e.title, &e.error)), t.said());
    t.same("saved with Ctrl+S");
}

/// The answer to an invitation that repeats: for one of them, or for all.
#[test]
fn answering_a_series() {
    let first = in_week(2) - Duration::days(7);
    let mut team = repeating("team0", "Team", first, 600, 60, &["RRULE:FREQ=WEEKLY;COUNT=3;BYDAY=TU"]);
    team["attendees"] = json!([{ "email": ME, "self": true, "responseStatus": "needsAction" }, { "email": "eve@example.com", "responseStatus": "accepted" }]);
    team["organizer"] = json!({ "email": "eve@example.com" });
    let mut t = week(vec![("work", team)]);
    let yes = |t: &Twin| t.there().iter().filter(|e| e.contains(&format!("{ME} accepted"))).count();
    for (choice, n) in [("All events", 3), ("Only this event", 1)] {
        t.r.click("Team");
        t.r.click("Yes");
        assert!(t.r.has("Answer for a repeating event") && yes(&t) == 0);
        t.r.click(choice);
        t.r.click("OK");
        assert_eq!(yes(&t), n);
        t.same(choice);
        t.r.ctrl(Key::Z);
        assert_eq!(yes(&t), 0);
        t.same("undone");
    }
}

/// The small month goes along, and a click in it goes to that day.
#[test]
fn the_small_month() {
    let mut r = clean(1250.0, 820.0, true);
    let label = |d: NaiveDate| d.format("%B %Y").to_string();
    for _ in 0..6 {
        r.key(Key::J);
    }
    let d = r.app.cursor;
    assert_eq!(d, today() + Duration::days(42));
    assert_eq!(r.app.mini, month_start(ym_of(d)));
    assert!(r.all(&label(d)).iter().any(|b| b.right() < 256.0), "in the sidebar");
    // the 15th of that month
    let p = r.all("15").into_iter().find(|b| b.right() < 256.0).unwrap().center();
    r.click_at(p);
    assert_eq!(r.app.cursor, month_start(ym_of(d)) + Duration::days(14));
    r.key(Key::T);
    assert_eq!((r.app.cursor, r.app.mini), (today(), month_start(ym_of(today()))));
}

/// A swipe sideways, or the wheel with Shift, goes to the next or previous week.
#[test]
fn swiping_sideways() {
    let mut r = clean(1250.0, 820.0, true);
    r.move_to(pos2(800.0, 500.0));
    let was = r.app.cursor;
    let wait = || std::thread::sleep(std::time::Duration::from_millis(360));
    r.swipe(-120.0);
    assert_eq!((r.app.cursor - was).num_days(), 7);
    r.swipe(-120.0);
    assert_eq!((r.app.cursor - was).num_days(), 7, "the same swipe goes on");
    wait();
    r.hold(egui::Modifiers::SHIFT);
    r.wheel(120.0);
    r.hold(egui::Modifiers::NONE);
    assert_eq!(r.app.cursor, was);
    // up and down scrolls the hours, and Ctrl zooms them
    wait();
    let (at, high) = (r.app.grid_offset, r.app.settings.hour_height);
    r.wheel(-200.0);
    assert!(r.app.cursor == was && r.app.grid_offset > at);
    r.hold(egui::Modifiers { ctrl: true, command: true, ..egui::Modifiers::NONE });
    r.wheel(100.0);
    r.hold(egui::Modifiers::NONE);
    assert!(r.app.settings.hour_height > high && r.app.cursor == was);
}

/// The year: a day opens it, and a month's name opens that month.
#[test]
fn the_year() {
    let mut r = clean(1250.0, 900.0, true);
    r.key(Key::Y);
    let y = today().year();
    assert!(r.has(&y.to_string()) && r.has(&today().format("%B").to_string()), "the month it is now is there to see");
    r.move_to(pos2(800.0, 500.0));
    r.wheel(5000.0);
    let p = r.all("March").into_iter().find(|b| b.left() > 256.0).unwrap();
    r.click_at(p.center());
    assert!(r.app.settings.view == View::Month && (r.app.cursor.year(), r.app.cursor.month()) == (y, 3), "{}", r.app.cursor);
    r.key(Key::Y);
    r.shot("x-year");
    // the 11th of the first month on screen
    let p = r.all("11").into_iter().filter(|b| b.left() > 256.0).min_by_key(|b| (b.top() as i32, b.left() as i32)).unwrap();
    r.click_at(p.center());
    assert!(r.app.settings.view != View::Year && r.app.cursor.day() == 11, "{}", r.app.cursor);
}

/// Views with another number of days or weeks.
#[test]
fn custom_views() {
    let mut r = clean(1250.0, 900.0, true);
    for (days, shown) in [(2, 2), (5, 5), (7, 7), (14, 14), (28, 28)] {
        r.app.settings.custom_days = days;
        r.key(Key::X);
        assert_eq!(r.app.visible_days().len(), shown, "{days}");
        let was = r.app.cursor;
        r.key(Key::J);
        assert_eq!((r.app.cursor - was).num_days(), days as i64);
        r.key(Key::K);
        assert_eq!(r.app.cursor, was);
        r.key(Key::W);
    }
}

/// "Show weekends" is off: the month and the custom view leave them out, too.
#[test]
fn without_weekends() {
    let date = |m: u32, d: u32| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
    // (a Wednesday)
    NOW.set(date(12, 23).and_hms_opt(9, 0, 0));
    for monday in [false, true] {
        let mut r = clean(1250.0, 900.0, monday);
        (r.app.settings.week_starts_monday, r.app.settings.show_weekends) = (monday, false);
        (r.app.settings.week_numbers, r.app.settings.custom_days) = (true, 4);
        for e in [event("work", "Over the weekend", 2, 4, 0), event("work", "Friday call", 2, 600, 30), event("work", "Saturday call", 3, 600, 30), event("work", "Sunday trip", 4, 1, 0)] {
            r.app.insert_local(e);
        }
        r.key(Key::M);
        let names = ["MON", "TUE", "WED", "THU", "FRI"].map(|d| r.find(d).center().x);
        assert!(names.windows(2).all(|w| w[1] - w[0] > 150.0) && !r.has("SAT") && !r.has("SUN"));
        // it's there on Friday, and on the Monday after that
        let two = r.all("Over the weekend");
        assert!(two.len() == 2 && two[0].left() > two[1].left() + 600.0 && two[0].top() < two[1].top() - 100.0, "{two:?}");
        assert!(!r.has("Saturday call") && !r.has("Sunday trip"));
        r.shot(&format!("x-month-no-weekends-{monday}"));
        // from Friday to Monday
        let call = r.find("Friday call").center();
        let monday_28 = pos2(names[0], two[1].center().y);
        r.drag(call, monday_28);
        let there = |r: &Rig, t: &str| r.app.buckets.values().flatten().find(|e| e.title == t).map(|e| (e.start_date(), e.last_date())).unwrap();
        assert_eq!(there(&r, "Friday call"), (date(12, 28), date(12, 28)));
        // a new one over the weekend
        let y = r.find("15").bottom() + 60.0;
        r.drag(pos2(names[4], y - 130.0), pos2(names[0], y));
        r.typing("Fair");
        r.key(Key::Enter);
        assert_eq!(there(&r, "Fair"), (date(12, 11), date(12, 14)));
        // the custom view takes the next days there are
        r.app.go_to(date(12, 23));
        r.key(Key::X);
        let days = |r: &Rig| r.app.visible_days().iter().map(|d| d.format("%-d").to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(days(&r), "23 24 25 28");
        r.key(Key::J);
        assert_eq!(days(&r), "29 30 31 1");
        r.key(Key::K);
        r.key(Key::K);
        assert_eq!(days(&r), "17 18 21 22");
        // over several days in the row of the whole days
        r.key(Key::T);
        r.settle();
        assert_eq!(r.all("Over the weekend").len(), 1);
        r.app.settings.custom_days = 14;
        r.key(Key::M);
        r.key(Key::X);
        assert_eq!(days(&r), "21 22 23 24 25 28 29 30 31 1");
        assert!(!r.has("SAT") && r.all("Over the weekend").len() == 2);
        // weeks with nothing but days of a weekend aren't there: Aug 1 is a Saturday, Jan 31 a Sunday
        r.key(Key::M);
        for (go, first, weeks) in [(date(8, 10), if monday { date(8, 3) } else { date(8, 2) }, 5), (NaiveDate::from_ymd_opt(2027, 1, 10).unwrap(), if monday { date(12, 28) } else { date(12, 27) }, 5)] {
            r.app.go_to(go);
            r.settle();
            assert_eq!(r.app.month_grid(), (first, weeks), "{go}");
        }
    }
}

/// Does something at random, the way people do: clicks, drags, scrolls, types. Says what.
pub fn anything(r: &mut Rig, d: &mut Dice) -> String {
    let (w, h) = (r.size.x, r.size.y);
    // (the planner has its own test like this one)
    if matches!(r.app.modal, Some(crate::app::Modal::Planner)) {
        r.key(Key::Escape);
        r.app.modal = None;
    }
    let anywhere = |d: &mut Dice| pos2(d.below(w as i64) as f32, d.below(h as i64) as f32);
    let titles = ["Team", "Party", "Gym", "Rent", "Dinner", "Trash", "Lunch", "Mom", "Dana"];
    let events: Vec<_> = r.texts().into_iter().filter(|(s, b)| titles.contains(&s.as_str()) && b.center().y > 60.0 && b.center().y < h - 10.0).collect();
    match d.below(34) {
        33 => {
            // a click on one of them in the today widget
            let mut all: Vec<_> = r.app.buckets.values().flatten().map(|e| (e.key(), e.start_date(), e.title.clone())).collect();
            all.sort();
            if all.is_empty() {
                return "nothing to show".into();
            }
            let (key, day, title) = d.one(&all);
            crate::handoff::want(crate::handoff::Wanted { key, day });
            r.frames(4);
            r.app.looking = None; // (one that isn't drawn comes up a moment later)
            format!("show {title:?} on {day}")
        }
        32 => {
            let t = NOW.get().unwrap() + Duration::minutes(d.one(&[5, 40, 400, 1440]));
            NOW.set(Some(t));
            format!("later: {t}")
        }
        24..=26 if !events.is_empty() => {
            let ((s, b), to) = (d.one(&events), anywhere(d));
            // (by its middle, or by an edge)
            let from = b.center() + vec2(0.0, d.one(&[0.0, 0.0, -9.0, 30.0]));
            r.drag(from, to);
            format!("drag {s:?} at {from:?} to {to:?}")
        }
        27 | 28 if !events.is_empty() => {
            let (s, b) = d.one(&events);
            r.click_at(b.center());
            let k = d.one(&[Key::E, Key::E, Key::Delete]);
            r.key(k);
            format!("{k:?} at {s:?}")
        }
        24..=28 if r.app.editor.is_some() => {
            r.ctrl(Key::Enter);
            "Ctrl+Enter".into()
        }
        29..=31 if r.app.scope.is_some() => {
            let s = d.one(&["Only this event", "This event and future events", "All events"]);
            if r.has(s) {
                r.click(s);
            }
            r.key(Key::Enter);
            format!("{s}, Enter")
        }
        0..=10 => {
            // something with text on it, mostly what's on top
            let mut all = r.texts();
            all.retain(|(s, b)| !s.trim().is_empty() && b.center().x > 0.0 && b.center().x < w && b.center().y > 0.0 && b.center().y < h);
            let n = all.len() as i64;
            let i = if d.often(50) { n - 1 - d.below(n.min(40)) } else { d.below(n) };
            let (s, b) = &all[i as usize];
            r.click_at(b.center());
            format!("click {s:?}")
        }
        11 | 12 => {
            let p = anywhere(d);
            r.click_at(p);
            format!("click at {p:?}")
        }
        13 => {
            let p = anywhere(d);
            r.right_click_at(p);
            format!("right-click at {p:?}")
        }
        14..=16 => {
            let (a, b) = (anywhere(d), anywhere(d));
            r.drag(a, b);
            format!("drag {a:?} to {b:?}")
        }
        17 | 18 => {
            let k = d.one(&[Key::Escape, Key::Enter, Key::Delete, Key::E, Key::C, Key::J, Key::K, Key::T, Key::W, Key::M, Key::X, Key::A, Key::Y, Key::D, Key::G, Key::S, Key::Tab, Key::Slash, Key::Questionmark, Key::ArrowDown, Key::ArrowLeft]);
            r.key(k);
            format!("{k:?}")
        }
        19 | 20 => {
            let s = d.one(&["Lunch", "ארוחה עם Dan", "25/12", "9:05", "7", "eve@example.com", "Team", " ", "https://example.com/a", "+3 weeks"]);
            r.typing(s);
            format!("type {s:?}")
        }
        21 => {
            let p = anywhere(d);
            r.move_to(p);
            let dy = d.one(&[-300.0, -60.0, 60.0, 300.0]);
            r.wheel(dy);
            format!("wheel {dy} at {p:?}")
        }
        22 => {
            r.ctrl(Key::Z);
            "Ctrl+Z".into()
        }
        _ => {
            let k = d.one(&[Key::Enter, Key::S, Key::A, Key::F]);
            r.ctrl(k);
            format!("Ctrl+{k:?}")
        }
    }
}

/// Clicks, drags, scrolls and types at random, all over the app: nothing breaks, what's on screen
/// is what's at Google, and Esc always leads back out.
#[test]
fn used_at_random() {
    for seed in seeds(3, 40) {
        let d = &mut Dice::new(seed + 4242);
        // (nothing is left from the one before, and it's some other day)
        let _ = std::fs::remove_dir_all(crate::config::data_dir());
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + Duration::days(d.below(800));
        NOW.set(day.and_hms_opt(d.below(24) as u32, d.below(60) as u32, 0));
        let (w, h) = d.one(&[(1250.0, 820.0), (900.0, 600.0), (640.0, 520.0), (1700.0, 1000.0)]);
        let mut t = Twin::new(w, h, some_events(d));
        t.g.strict.store(d.often(50), std::sync::atomic::Ordering::Relaxed);
        // (also on a slow PC, where fades are over after a few frames)
        (t.r.wait, t.r.pace) = (4, d.one(&[1.0 / 60.0, 1.0 / 20.0]));
        let s = &mut t.r.app.settings;
        (s.week_starts_monday, s.use_24h, s.show_weekends, s.week_numbers) = (d.often(50), d.often(70), d.often(70), d.often(50));
        s.custom_days = d.one(&[2, 4, 7, 14, 28]);
        s.second_tz = d.often(20).then(|| "Asia/Tokyo".into());
        t.same("at first");
        let mut did: Vec<String> = vec![];
        for _ in 0..80 {
            let what = anything(&mut t.r, d);
            did.push(format!("{what} [{}]", t.said()));
            if std::env::var("SAY").is_ok() {
                eprintln!("{}", did[did.len() - 1]);
            }
            let about = format!("seed {seed}:\n{}", did[did.len().saturating_sub(7)..].join("\n"));
            t.r.rest(&about);
            t.same_but_those(&about);
            t.sync();
            t.r.frames(1);
        }
        for _ in 0..12 {
            t.r.key(Key::Escape);
        }
        let a = &t.r.app;
        let open = [a.popup.is_some(), a.editor.is_some(), a.quick.is_some(), a.modal.is_some(), a.scope.is_some(), a.day_list.is_some(), a.search.open, a.dragging()];
        if open.contains(&true) {
            t.r.shot(&format!("x-stuck-{seed}"));
        }
        assert!(open.iter().all(|x| !x), "seed {seed}: still open: {open:?}\n{}", did[did.len() - 7..].join("\n"));
    }
}

/// Midnight while the app is open: what's on screen moves on with the day, unless it's another one.
#[test]
fn the_next_day() {
    let at = |d: u32, h: u32, m: u32| NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, m, 0);
    NOW.set(at(31, 23, 59));
    let mut r = clean(1250.0, 820.0, true);
    r.key(Key::D);
    assert!(r.has("December 31, 2026"));
    NOW.set(at(31, 23, 59).map(|t| t + Duration::minutes(2)));
    r.settle();
    assert!(r.has("January 1, 2027") && r.has("January 2027") && r.app.today == today(), "today follows, and so does the small month");
    // someone looking at another day stays there
    NOW.set(at(5, 23, 59));
    r.settle();
    r.key(Key::T);
    r.key(Key::J);
    assert!(r.has("December 6, 2026"));
    NOW.set(at(6, 0, 1));
    r.settle();
    r.key(Key::J);
    assert!(r.has("December 7, 2026"));
    NOW.set(at(8, 9, 0));
    r.settle();
    assert!(r.has("December 7, 2026"));
    r.key(Key::T);
    assert!(r.has("December 8, 2026"));
}

/// Links, the place, the meeting, files and guests: what a click on them opens.
#[test]
fn what_a_click_opens() {
    use crate::outside::noted;
    let mut r = clean(1250.0, 1000.0, true);
    let mut e = event("work", "Review", 0, 600, 60);
    e.location = "Café & Bar, Herzl 12".into();
    e.meet = Some("https://meet.google.com/abc-defg-hij".into());
    e.description = "Read <a href=\"https://example.com/a?b=1&amp;c=2\">this</a> before, not file:///C:/x or javascript:alert(1)".into();
    e.link = Some("https://www.google.com/calendar/event?eid=abc".into());
    e.attachments = vec![Attachment { title: "Slides".into(), url: "https://drive.google.com/open?id=1".into(), ..Default::default() }, Attachment { title: "Odd".into(), url: "file:///C:/Windows/notepad.exe".into(), ..Default::default() }];
    let guest = |email: &str, me: bool| Attendee { email: email.into(), is_self: me, status: "accepted".into(), ..Default::default() };
    e.attendees = vec![guest(ME, true), guest("eve@example.com", false), guest("dan+x@example.com", false)];
    r.app.insert_local(e);
    r.app.scroll_to_now = true;
    r.settle();
    r.click("Review");
    noted();
    let mut opens = |what: &str| {
        r.click(what);
        noted()
    };
    assert_eq!(opens("Join with Google Meet"), ["https://meet.google.com/abc-defg-hij"]);
    assert_eq!(opens("Café & Bar, Herzl 12"), ["https://www.google.com/maps/search/?api=1&query=Caf%C3%A9%20%26%20Bar%2C%20Herzl%2012"]);
    assert_eq!(opens("\u{e8a7}  example.com/a?b=1&c=2"), ["https://example.com/a?b=1&c=2"]);
    assert_eq!(opens("Slides"), ["https://drive.google.com/open?id=1"]);
    assert_eq!(opens("Odd"), [""; 0], "only links to the web");
    assert_eq!(opens("✉  Email guests"), ["mailto:eve@example.com,dan%2Bx@example.com?subject=Review"]);
    assert!(!r.has("\u{e8a7}  file") && r.app.popup.is_some());
    r.key(Key::Escape);
    let block = r.find("Review").center();
    r.right_click_at(block);
    r.click("\u{e8a7}   Open in Google Calendar");
    assert_eq!(noted(), ["https://www.google.com/calendar/event?eid=abc"]);
}

/// Back and forward at the side of the mouse, in each view; not behind a window.
#[test]
fn the_mouses_side_buttons() {
    let mut r = clean(1250.0, 820.0, true);
    r.move_to(pos2(700.0, 500.0));
    for view in crate::config::ALL_VIEWS {
        r.app.settings.view = view;
        r.settle();
        let was = r.app.cursor;
        r.side_button(true);
        assert!(r.app.cursor < was, "{view:?}");
        r.side_button(false);
        assert_eq!(r.app.cursor, was, "{view:?}");
    }
    let was = r.app.cursor;
    r.key(Key::S);
    r.side_button(true);
    assert!(r.app.cursor == was && r.app.modal.is_some());
}

/// What doesn't fit is in a tooltip: when, what and where.
#[test]
fn pointing_at_an_event() {
    let mut r = clean(1250.0, 820.0, true);
    let long = "A very long name that surely doesn't fit into one column of the week";
    r.app.insert_local(Event { location: "Main street 5".into(), ..event("work", long, 0, 600, 30) });
    r.app.insert_local(event("work", "Short", 0, 840, 60));
    r.settle();
    let at = |r: &Rig, t: &str| r.texts().into_iter().find(|(s, _)| s.starts_with(t)).unwrap().1.center();
    let p = at(&r, "A very");
    r.move_to(p);
    r.frames(60);
    assert!(r.has(long) && r.has("10:00 – 10:30") && r.has("Main street 5"), "{:?}", r.texts());
    r.shot("x-tip");
    // away with it when the mouse goes on
    r.move_to(pos2(700.0, 700.0));
    r.frames(30);
    assert!(!r.has("Main street 5"));
}

/// Opens the settings and scrolls to this line. Where it is.
#[track_caller]
fn setting(r: &mut Rig, tab: &str, label: &str) -> Pos2 {
    if r.app.modal.is_none() {
        r.key(Key::S);
        r.click(tab);
    }
    r.move_to(pos2(620.0, 500.0));
    r.wheel(5000.0);
    for _ in 0..30 {
        if r.all(label).iter().any(|b| b.top() > 210.0 && b.bottom() < 700.0) {
            break;
        }
        r.wheel(-120.0);
    }
    r.find(label).center()
}

/// Picks `new` in the list on the line of `label`, where it says `now`.
#[track_caller]
fn choose(r: &mut Rig, tab: &str, label: &str, now: &str, new: &str) {
    let at = setting(r, tab, label);
    let list = r.all(now).into_iter().map(|b| b.center()).find(|p| (p.y - at.y).abs() < 12.0 && p.x > at.x).unwrap_or_else(|| panic!("{label} isn't {now}: {:?}", r.texts()));
    r.click_at(list);
    // (a long list scrolls)
    for _ in 0..12 {
        if r.all(new).len() > r.all(now).len().min(1) || new != now && !r.all(new).is_empty() {
            break;
        }
        r.wheel(-100.0);
    }
    r.click(new);
}

/// Every setting does what it says, and is still there the next time.
#[test]
fn every_setting() {
    // (a Wednesday)
    NOW.set(NaiveDate::from_ymd_opt(2026, 12, 23).unwrap().and_hms_opt(9, 0, 0));
    let mut r = clean(1250.0, 900.0, true);
    let me = Attendee { email: ME.into(), is_self: true, status: "declined".into(), ..Default::default() };
    r.app.insert_local(Event { attendees: vec![me], ..event("work", "Not going", 0, 660, 60) });
    r.settle();
    let toggle = |r: &mut Rig, tab: &str, label: &str| {
        let p = setting(r, tab, label);
        r.click_at(p);
        r.key(Key::Escape);
        assert!(r.app.modal.is_none(), "{label}");
    };
    let g = "General";
    let days = |r: &Rig| {
        let mut v: Vec<(f32, String)> = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"].iter().flat_map(|d| r.all(d).into_iter().map(|b| (b.left(), d.to_string()))).collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v.into_iter().map(|x| x.1).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(days(&r), "SUN MON TUE WED THU FRI SAT");
    toggle(&mut r, g, "Start week on Monday");
    assert_eq!(days(&r), "MON TUE WED THU FRI SAT SUN");
    toggle(&mut r, g, "Show weekends");
    assert_eq!(days(&r), "MON TUE WED THU FRI");
    r.key(Key::M);
    assert_eq!(days(&r), "MON TUE WED THU FRI");
    r.key(Key::W);
    assert!(r.has("Not going") && !r.has("W52"));
    toggle(&mut r, g, "Show declined events");
    toggle(&mut r, g, "Show week numbers");
    assert!(!r.has("Not going") && r.has("W52"));
    assert!(r.has("10:00") && !r.has("10AM"));
    toggle(&mut r, g, "24-hour time");
    assert!(!r.has("10:00") && r.has("10AM"));
    // how long a new event is
    let new = |r: &mut Rig| {
        r.key(Key::C);
        let q = r.app.quick.as_ref().unwrap();
        let (s, e) = crate::app::App::editor_times(&q.ed);
        r.key(Key::Escape);
        (e - s).num_minutes()
    };
    assert_eq!(new(&mut r), 60);
    choose(&mut r, g, "Default event duration", "1 hr", "30 mins");
    r.key(Key::Escape);
    assert_eq!(new(&mut r), 30);
    toggle(&mut r, g, "Speedy meetings");
    assert_eq!(new(&mut r), 25);
    choose(&mut r, g, "Custom view", "4 days", "3 weeks");
    r.key(Key::Escape);
    r.key(Key::X);
    assert_eq!(r.app.visible_days().len(), 15, "without the weekends");
    r.key(Key::W);
    // taller hours
    let at = setting(&mut r, g, "Hour height");
    let slider = r.find("Hour height").right() + 8.0;
    r.drag(pos2(slider + 30.0, at.y), pos2(slider + 95.0, at.y));
    let high = r.app.settings.hour_height;
    assert!(high > 80.0, "{high}");
    choose(&mut r, g, "Also show dates from", "None", "Hebrew, English month names");
    r.key(Key::Escape);
    assert!(r.has("13 Tevet"), "{:?}", r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
    choose(&mut r, g, "Also show dates from", "Hebrew, English month names", "Hebrew, in Hebrew letters");
    r.key(Key::Escape);
    assert!(r.has("י״ג טבת") && !r.has("Tevet"));
    toggle(&mut r, g, "Light");
    assert!(!r.app.pal.dark);
    toggle(&mut r, g, "Dark");
    assert!(r.app.pal.dark);
    // notifications: the helper reads them from the file
    let n = "Notifications";
    let saved = || serde_json::to_value(crate::config::Settings::load()).unwrap();
    let mut last = saved();
    let mut changes = |what: &str, key: &str, to: Value| {
        let now = saved();
        let diff: Vec<&String> = now.as_object().unwrap().iter().filter(|(k, v)| last[k.as_str()] != **v).map(|x| x.0).collect();
        assert!(diff == [key] && now[key] == to, "{what}: {diff:?} {}", now[key]);
        last = now;
    };
    for (label, key) in [("Notify me when it starts", "notify_every_start"), ("Notify me when it ends", "notify_every_end")] {
        toggle(&mut r, n, label);
        changes(label, key, json!(true));
    }
    toggle(&mut r, n, "Calendar popup");
    changes("style", "notify_style", json!("Popup"));
    for (label, now, new, key, to) in [
        ("Position", "Bottom right", "Top center", "popup_pos", "TopCenter"),
        ("Screen", "Main screen", "Screen with the mouse", "popup_screen", "Mouse"),
        ("Color", "Same as the app", "Event's color", "popup_theme", "EventColor"),
        ("Size", "Normal", "Large", "popup_size", "Large"),
        ("Animation", "Slide in", "Just appear", "popup_anim", "None"),
    ] {
        choose(&mut r, n, label, now, new);
        changes(label, key, json!(to));
    }
    choose(&mut r, n, "Corners", "Rounded", "Square");
    changes("corners", "popup_rounded", json!(false));
    choose(&mut r, n, "Goes away", "When I close it", "After 30 seconds");
    changes("goes away", "popup_timeout", json!(30));
    r.shot("x-settings-popup");
    r.key(Key::Escape);
    toggle(&mut r, n, "Wait while a full-screen app, game or presentation is running");
    changes("full screen", "popup_wait_fullscreen", json!(false));
    toggle(&mut r, n, "Keep playing until I snooze or dismiss it");
    changes("repeat", "notify_repeat", json!(true));
    choose(&mut r, n, "Default snooze", "5 minutes", "2 hours");
    changes("snooze", "snooze_minutes", json!(120));
    r.key(Key::Escape);
    let at = setting(&mut r, n, "Volume");
    let slider = r.find("Volume").right() + 8.0;
    r.drag(pos2(slider + 78.0, at.y), pos2(slider, at.y));
    changes("volume", "notify_volume", json!(0));
    r.key(Key::Escape);
    toggle(&mut r, n, "Play a sound");
    changes("sound", "notify_sound", json!(false));
    toggle(&mut r, n, "Windows notification");
    changes("style", "notify_style", json!("Windows"));
    toggle(&mut r, n, "Desktop notifications for event reminders");
    changes("on", "notifications", json!(false));
    // all of it is there when the app starts again
    let was = serde_json::to_value(&r.app.settings).unwrap();
    let again = Rig::new(1250.0, 900.0, true);
    let mut now = serde_json::to_value(&again.app.settings).unwrap();
    now["theme"] = was["theme"].clone(); // (the rig sets that one)
    assert_eq!(now, was);
}

/// Time zones, by typing a city.
#[test]
fn cities_in_the_world_clock() {
    let mut r = clean(1250.0, 900.0, true);
    r.key(Key::S);
    r.move_to(pos2(620.0, 500.0));
    while !r.has("Add a city or time zone") || r.find("Add a city or time zone").bottom() > 700.0 {
        r.wheel(-200.0);
    }
    r.click("Add a city or time zone");
    r.typing("new y");
    assert!(r.has("New York  (UTC-05:00)"));
    r.shot("x-cities");
    r.key(Key::Enter);
    assert_eq!(r.app.settings.world_clock, ["America/New_York"]);
    let y = r.find("Secondary time zone").center().y;
    let none = r.all("None").into_iter().map(|b| b.center()).find(|p| (p.y - y).abs() < 10.0).unwrap();
    r.click_at(none);
    r.typing("tokyo");
    r.click("Tokyo  (UTC+09:00)");
    assert_eq!(r.app.settings.second_tz.as_deref(), Some("Asia/Tokyo"));
    r.shot("x-cities2");
    r.key(Key::Escape);
    assert!(r.app.modal.is_none() && r.has("World clock") && r.has("New York") && r.has("GMT+09"));
    r.shot("x-cities3");
}

/// Messages go away by themselves, but not from under the mouse, and not before you're back in
/// the window.
#[test]
fn messages_wait_for_you() {
    let mut r = clean(1250.0, 820.0, true);
    let older = |r: &mut Rig, secs: u64| {
        let t = r.app.toast.as_mut().unwrap();
        t.at = t.at.checked_sub(std::time::Duration::from_secs(secs)).unwrap();
        r.frames(3);
    };
    let text = "Couldn't save: something";
    r.app.notify(text.into());
    r.frames(3);
    older(&mut r, 5);
    assert!(r.has(text));
    older(&mut r, 2);
    assert!(!r.has(text));
    // the mouse is on its way to the button
    r.app.notify(text.into());
    r.frames(20);
    let p = r.find(text).center();
    r.move_to(p);
    older(&mut r, 30);
    assert!(r.has(text));
    r.move_to(pos2(700.0, 300.0));
    older(&mut r, 1);
    assert!(r.has(text), "there's a moment left");
    older(&mut r, 2);
    assert!(!r.has(text));
    // it came while you were in another window
    r.elsewhere = true;
    r.frames(2);
    r.app.notify(text.into());
    older(&mut r, 1000);
    assert!(r.has(text));
    r.elsewhere = false;
    r.frames(2);
    assert!(r.has(text));
    older(&mut r, 7);
    assert!(!r.has(text));
    // one that was there before doesn't wait
    r.app.notify(text.into());
    r.elsewhere = true;
    older(&mut r, 7);
    assert!(!r.has(text));
}
