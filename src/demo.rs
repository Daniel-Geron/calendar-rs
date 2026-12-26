//! `gcal --demo`: fake calendars and events so the UI can be tried without a Google account.

use crate::app::App;
use crate::birthdays::{self, BIRTHDAYS_CAL};
use crate::model::*;
use chrono::{Datelike, Duration};

pub fn fill(app: &mut App) {
    app.calendars = vec![
        Calendar { id: "me@example.com".into(), name: "Alex Doe".into(), color: [0x03, 0x9b, 0xe5], primary: true, writable: true, owner: true, selected: true, time_zone: Some("Asia/Jerusalem".into()), default_reminders: vec![Reminder { method: "popup".into(), minutes: 10 }], ..Default::default() },
        Calendar { id: "work".into(), name: "Work".into(), color: [0x0b, 0x80, 0x43], primary: false, writable: true, owner: true, selected: true, ..Default::default() },
        Calendar { id: "family".into(), name: "Family".into(), color: [0x8e, 0x24, 0xaa], primary: false, writable: true, selected: true, ..Default::default() },
        Calendar { id: "holidays".into(), name: "Holidays".into(), color: [0xf4, 0x51, 0x1e], primary: false, writable: false, selected: true, ..Default::default() },
        birthdays::calendar(),
    ];
    let today = right_now().date_naive();
    // `GCAL_DEMO_ENGLISH=1` swaps the Hebrew samples for English ones (README screenshots).
    let en = std::env::var_os("GCAL_DEMO_ENGLISH").is_some();
    let t = |he: &'static str, english: &'static str| if en { english } else { he };
    let mut n = 0;
    let mut add = |cal: &str, title: &str, day: i64, start_min: i64, len_min: i64, all_day: bool, loc: &str| {
        n += 1;
        let d = today + Duration::days(day);
        let (s, e) = if all_day {
            (local_midnight(d), local_midnight(d + Duration::days(len_min.max(1))))
        } else {
            let s = local_at(d, start_min);
            (s, s + Duration::minutes(len_min))
        };
        let ev = Event {
            id: format!("demo{n}"),
            cal_id: cal.into(),
            title: title.into(),
            description: if title.contains("Standup") {
                "Daily sync.\nAgenda: blockers, plans.".into()
            } else if title.contains("1:1") {
                "Notes in the <a href=\"https://docs.google.com/document/d/demo\">shared doc</a>.<br>Feedback form: https://forms.gle/demo".into()
            } else {
                String::new()
            },
            location: loc.into(),
            color_id: None,
            link: None,
            meet: if title.contains("Standup") || title.contains("1:1") { Some("https://meet.google.com/abc-defg-hij".into()) } else { None },
            all_day,
            start: s,
            end: e,
            recurring_event_id: title.contains("Standup").then(|| "standup".to_string()),
            orig_start: title.contains("Standup").then_some(s),
            attendees: if title.contains("1:1") {
                vec![
                    Attendee { email: "me@example.com".into(), status: "accepted".into(), is_self: true, organizer: true, ..Default::default() },
                    Attendee { email: "sam@example.com".into(), name: Some("Sam Lee".into()), status: "tentative".into(), ..Default::default() },
                ]
            } else {
                vec![]
            },
            use_default_reminders: true,
            visibility: "default".into(),
            guests_can_invite: true,
            guests_can_see: true,
            self_organizer: true,
            ..Default::default()
        };
        for ym in months_between(ev.start_date(), ev.last_date()) {
            app.buckets.entry((ev.cal_id.clone(), ym)).or_default().push(ev.clone());
        }
    };
    for k in -35..45 {
        let d = today + Duration::days(k);
        let wd = d.weekday().num_days_from_monday();
        if wd < 5 {
            add("work", "Standup", k, 9 * 60 + 30, 15, false, "");
        }
        match (k.rem_euclid(7), wd) {
            (0, _) => add("work", "Design review", k, 11 * 60, 60, false, "Room 4B"),
            (1, _) => add("me@example.com", "Gym", k, 7 * 60, 60, false, "Downtown Fitness"),
            (2, _) => add("work", "1:1 with Sam", k, 14 * 60, 30, false, ""),
            (3, _) => add("family", "Dinner with parents", k, 19 * 60, 120, false, "Mom's place"),
            (4, _) => add("work", "Sprint planning", k, 13 * 60, 90, false, ""),
            _ => {}
        }
        if k % 5 == 0 {
            add("work", "Focus time", k, 14 * 60, 120, false, "");
            add("work", "Customer call", k, 14 * 60 + 30, 45, false, "");
        }
    }
    add("family", "Trip to the coast", 3, 0, 3, true, "Seaside");
    add("holidays", "Holiday", 10, 0, 1, true, "");
    add("me@example.com", "Dentist", 1, 8 * 60, 45, false, "12 Main St");
    add("me@example.com", "Pay rent", 0, 0, 1, true, "");
    add("family", t("ארוחת שישי אצל סבתא", "Dinner at Grandma's"), 4, 19 * 60, 120, false, t("רחוב הרצל 12, תל אביב", "12 Oak Street"));
    add("me@example.com", t("פגישה עם Dan בשעה 12:30", "Lunch with Dan"), 2, 12 * 60 + 30, 60, false, "");
    let day = today + Duration::days(6);
    let birthday = birthdays::body(t("יום הולדת לאמא", "Mom's birthday"), day, None);
    crate::edits::occurrences(BIRTHDAYS_CAL, &birthday, day, day).into_iter().flatten().for_each(|e| app.insert_local(e));
    app.masters.insert((BIRTHDAYS_CAL.into(), birthday["id"].as_str().unwrap_or_default().into()), birthday);
    // tasks: two already in Google Tasks, two waiting for their time
    use crate::tasks::{GTask, SchedTask, TaskList};
    app.task_lists = vec![TaskList { id: "l1".into(), title: "My Tasks".into() }];
    let gt = |id: &str, title: &str, k: i64, done: bool| GTask {
        id: id.into(),
        list: "l1".into(),
        title: title.into(),
        due: Some(today + Duration::days(k)),
        done,
        ..Default::default()
    };
    app.gtasks = vec![gt("a", "Call the bank", 0, false), gt("b", "Return library books", -1, true)];
    // tasks without a date (listed in the sidebar)
    for (id, title) in [("u1", t("לקנות מתנה לדנה", "Buy a gift for Dana")), ("u2", "Renew passport")] {
        app.gtasks.push(GTask { id: id.into(), list: "l1".into(), title: title.into(), ..Default::default() });
    }
    app.schedule = vec![
        SchedTask {
            id: "s1".into(),
            list: "l1".into(),
            title: t("לקנות מתנה לדנה", "Buy a gift for Dana").into(),
            date: today + Duration::days(5),
            minute: Some(15 * 60 + 15),
            ..Default::default()
        },
        SchedTask {
            id: "s2".into(),
            list: "l1".into(),
            title: "Water the plants".into(),
            date: today + Duration::days(1),
            minute: Some(8 * 60),
            rrule: Some("RRULE:FREQ=WEEKLY;BYDAY=MO,TH".into()),
            ..Default::default()
        },
    ];
    app.gtasks.push(gt("c", t("לשלם חשבון חשמל", "Pay the electric bill"), -1, true));
    app.task_meta.insert(
        crate::tasks::series_key("l1", t("לשלם חשבון חשמל", "Pay the electric bill")),
        crate::tasks::TaskMeta { minute: Some(8 * 60 + 15), rrule: Some("RRULE:FREQ=WEEKLY;BYDAY=SU,TU,FR".into()), start: Some(today - Duration::days(1)), ..Default::default() },
    );
    // the standup series' rule (Mon-Fri), as Google would return it
    if let Some(ev) = app.buckets.values().flatten().filter(|e| e.recurring_event_id.as_deref() == Some("standup")).min_by_key(|e| e.start).cloned() {
        let mut master = crate::api::event_body(&ev);
        master["id"] = serde_json::json!("standup");
        master["recurrence"] = serde_json::json!(["RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR"]);
        app.masters.insert((ev.cal_id.clone(), "standup".into()), master);
    }
    app.ensure_tasks_calendar();
    app.rebuild_tasks();
    // `GCAL_DEMO_SHOT=planner|popup` opens that part of the UI (for README screenshots).
    match std::env::var("GCAL_DEMO_SHOT").as_deref() {
        Ok("planner") => {
            let mut cfg = crate::planner::PlanSettings { days: 4, seed: 3, hint_done: true, ..Default::default() };
            if let Some(g) = cfg.acts.iter_mut().find(|a| a.name == "Gaming") {
                g.options = "Racing, Puzzle, Strategy".into();
            }
            app.planner = Some(crate::planui::PlanUi::new(cfg, today + Duration::days(1)));
            app.open_planner();
        }
        Ok("popup") => {
            if let Some(ev) = app.buckets.values().flatten().filter(|e| e.title.starts_with("1:1") && e.start_date() >= today).min_by_key(|e| e.start) {
                let anchor = egui::Rect::from_min_size(egui::pos2(973.0, 640.0), egui::vec2(113.0, 20.0));
                app.cursor = ev.start_date();
                app.popup = Some(crate::app::Popup { key: ev.key(), anchor, opened: 0 });
            }
        }
        Ok(_) => {}
        Err(_) => app.notify("Demo mode: changes stay local and are not saved.".into()),
    }
}
