//! Modern Windows notifications ("toasts") with a snooze picker, Dismiss and Join buttons.
//!
//! An unpackaged app can show toasts once its AppUserModelID is registered under
//! `HKCU\Software\Classes\AppUserModelId`. Clicking the toast opens the `gcalrs:` link, which
//! starts the app (and says what to show, see `handoff.rs`).
//!
//! Windows could snooze them itself, but it would show the very same text again, and "In 10 min"
//! isn't true five minutes later. So the helper hears what was chosen and shows it again.
//!
//! Reminders stay on the screen until they're answered. Windows shows three of them at most, and
//! any more wait behind those, unseen. So a new one takes the place of an older one about the same
//! event, and if that isn't enough, the oldest moves to the notification center.

use crate::notify::{Content, Moment};
use chrono::{DateTime, Local};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{IReference, TypedEventHandler};
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier};
use windows::core::{HSTRING, IInspectable, Interface, Ref, Result};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

pub const AUMID: &str = "gcal-rs.Calendar";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn set(key: &str, name: Option<&str>, value: &str) {
    let k = wide(key);
    let n = name.map(wide);
    let v = wide(value);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            k.as_ptr(),
            n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
            REG_SZ,
            v.as_ptr() as *const _,
            (v.len() * 2) as u32,
        );
    }
}

/// Registers the app's notification identity (name + icon) and the `gcalrs:` link.
/// Cheap and idempotent; called whenever the helper starts.
pub fn register() {
    let icon = crate::config::data_dir().join("icon.png");
    let (rgba, w, h) = crate::icon::rgba(128);
    let png = crate::icon::png(&rgba, w, h);
    if std::fs::read(&icon).ok().as_deref() != Some(&png[..]) {
        let _ = std::fs::write(&icon, png); // also replaces the picture from older versions
    }
    let key = format!(r"Software\Classes\AppUserModelId\{AUMID}");
    set(&key, Some("DisplayName"), "Calendar");
    set(&key, Some("IconUri"), &icon.to_string_lossy());
    set(&key, Some("IconBackgroundColor"), "FFFFFFFF");
    if let Ok(exe) = std::env::current_exe() {
        set(r"Software\Classes\gcalrs", None, "URL:Calendar");
        set(r"Software\Classes\gcalrs", Some("URL Protocol"), "");
        set(r"Software\Classes\gcalrs\shell\open\command", None, &format!("\"{}\" \"%1\"", exe.display()));
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// What Windows calls the box with the choices, the Snooze button, and the choice that isn't minutes.
const BOX: &str = "snoozeTime";
const SNOOZE: &str = "snooze";
const UNTIL_START: &str = "start";

/// How many reminders fit on the screen.
const ROOM: usize = 3;
/// One that has been there this long makes room for a newer one. (When many come at once, they
/// wait for each other: dismissing one shows the next.)
const SEEN: Duration = Duration::from_secs(5 * 60);
/// How long one takes to leave the screen. Windows can lose others that come meanwhile.
const LEAVING: Duration = Duration::from_secs(1);

/// A reminder that was put on the screen.
struct Open {
    about: String,
    toast: ToastNotification,
    /// The same one for the notification center.
    kept: String,
    since: Instant,
    /// Not on the screen any more: dismissed, snoozed, opened, or in the notification center.
    gone: Arc<AtomicBool>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(vec![]) };
    /// The last ones, wherever they are now: in the notification center they can still be snoozed,
    /// and that's only heard as long as they're kept.
    static HEARD: RefCell<VecDeque<ToastNotification>> = const { RefCell::new(VecDeque::new()) };
}

/// What the box beside Snooze offers. Windows allows at most 5 choices: a spread from 1 minute to an
/// hour, with the default snooze swapped in for the closest one if it isn't there. If the event
/// starts in a while (`start`, in minutes), "until it starts" (None) is one of them.
fn choices(default: u32, start: Option<i64>) -> Vec<Option<u32>> {
    let mut v = vec![1u32, 5, 10, 30, 60];
    if !v.contains(&default) {
        let i = (0..v.len()).min_by_key(|&i| v[i].abs_diff(default)).unwrap_or(0);
        v[i] = default;
        v.sort_unstable();
    }
    let Some(start) = start else { return v.into_iter().map(Some).collect() };
    // (that takes the place of the longest one after the start, or else of the shortest)
    let late = v.iter().rposition(|c| *c != default && *c as i64 >= start);
    let out = late.or_else(|| v.iter().position(|c| *c != default));
    out.map(|i| v.remove(i));
    std::iter::once(None).chain(v.into_iter().map(Some)).collect()
}

/// `kept`: only for the notification center, as if it had come at `now`.
fn xml(c: &Content, now: DateTime<Local>, snooze: u32, sound: bool, kept: bool) -> String {
    let mut x = String::new();
    let kind = match (kept, c.reminder) {
        (true, _) => format!(r#" displayTimestamp="{}""#, now.to_utc().format("%Y-%m-%dT%H:%M:%SZ")),
        (false, true) => r#" scenario="reminder""#.into(),
        (false, false) => String::new(),
    };
    let link = c.wanted().map_or("gcalrs:open".into(), |w| w.link());
    x += &format!(r#"<toast{kind} activationType="protocol" launch="{}">"#, esc(&link));
    x += r#"<visual><binding template="ToastGeneric">"#;
    x += &format!("<text>{}</text>", esc(&c.title));
    for l in c.lines(now).iter().filter(|l| !l.starts_with(crate::popup::SNOOZED_UNTIL)).take(2) {
        x += &format!("<text>{}</text>", esc(l));
    }
    x += "</binding></visual><actions>";
    if c.reminder && !kept {
        // (one about nothing is only a test: nobody is there to hear what's chosen)
        let test = c.about.is_empty();
        let start = c.starts_later(now).filter(|_| !test).map(|t| (t - now).num_minutes());
        x += &format!(r#"<input id="{BOX}" type="selection" defaultInput="{snooze}">"#);
        for m in choices(snooze, start) {
            x += &match m {
                Some(m) => format!(r#"<selection id="{m}" content="{}"/>"#, crate::config::snooze_name(m)),
                None => format!(r#"<selection id="{UNTIL_START}" content="Until it starts"/>"#),
            };
        }
        let (by, name) = if test { ("system", "") } else { ("foreground", "Snooze") };
        x += &format!(r#"</input><action activationType="{by}" arguments="{SNOOZE}" hint-inputId="{BOX}" content="{name}"/>"#);
    }
    if let Some(j) = c.join.as_ref().filter(|j| crate::model::is_web_link(j)) {
        x += &format!(r#"<action activationType="protocol" arguments="{}" content="Join"/>"#, esc(j));
    }
    x += r#"<action activationType="system" arguments="dismiss" content=""/>"#;
    x += "</actions>";
    if !sound {
        x += r#"<audio silent="true"/>"#;
    } else if c.reminder {
        x += r#"<audio src="ms-winsoundevent:Notification.Reminder"/>"#;
    }
    x + "</toast>"
}

fn load(xml: &str) -> Result<ToastNotification> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    ToastNotification::CreateToastNotification(&doc)
}

/// What was chosen in the box, if that's what someone clicked: how many minutes, or `UNTIL_START`.
fn snoozed(e: &IInspectable) -> Option<String> {
    let e: ToastActivatedEventArgs = e.cast().ok()?;
    if e.Arguments().ok()? != SNOOZE {
        return None;
    }
    let chosen = || -> Result<String> { Ok(e.UserInput()?.Lookup(&HSTRING::from(BOX))?.cast::<IReference<HSTRING>>()?.Value()?.to_string()) };
    Some(chosen().unwrap_or_default())
}

/// When a reminder comes back that was snoozed `now`. `default`: if it's not clear for how long.
fn back(c: &Content, chosen: &str, now: DateTime<Local>, default: u32) -> DateTime<Local> {
    match c.moment {
        Moment::Starts { start, .. } if chosen == UNTIL_START && start > now => start,
        _ => now + chrono::Duration::minutes(chosen.parse().unwrap_or(default) as i64),
    }
}

/// Shows these together, with one sound. `snooze`: the default choice in minutes.
pub fn show(new: &[Content], now: DateTime<Local>, snooze: u32, sound: bool) -> Result<()> {
    let snooze = snooze.max(1);
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
    if make_room(&notifier, new) {
        std::thread::sleep(LEAVING);
    }
    for (i, c) in new.iter().enumerate() {
        let toast = load(&xml(c, now, snooze, sound && i == 0, false))?;
        if !c.reminder {
            notifier.Show(&toast)?; // (goes away by itself)
            continue;
        }
        let gone = Arc::new(AtomicBool::new(false));
        let (a, b) = (gone.clone(), gone.clone());
        let what = c.clone();
        toast.Activated(&TypedEventHandler::new(move |_, e: Ref<IInspectable>| {
            a.store(true, Ordering::Relaxed);
            if let Some(chosen) = e.as_ref().and_then(snoozed) {
                crate::popup::snooze_until(what.clone(), back(&what, &chosen, Local::now(), snooze));
            }
            Ok(())
        }))?;
        toast.Dismissed(&TypedEventHandler::new(move |_, _| {
            b.store(true, Ordering::Relaxed);
            Ok(())
        }))?;
        notifier.Show(&toast)?;
        let kept = xml(c, now, snooze, false, true);
        HEARD.with(|h| {
            let mut h = h.borrow_mut();
            h.push_back(toast.clone());
            if h.len() > 50 {
                h.pop_front();
            }
        });
        OPEN.with(|o| o.borrow_mut().push(Open { about: c.about.clone(), toast, kept, since: Instant::now(), gone }));
    }
    Ok(())
}

/// Takes older reminders off the screen for these new ones. True if there were any.
fn make_room(notifier: &ToastNotifier, new: &[Content]) -> bool {
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.retain(|x| !x.gone.load(Ordering::Relaxed));
        let before = o.len();
        o.retain(|x| {
            let same = new.iter().any(|c| c.about == x.about);
            if same {
                let _ = notifier.Hide(&x.toast);
            }
            !same
        });
        while o.len() + new.len() > ROOM && o.first().is_some_and(|x| x.since.elapsed() >= SEEN) {
            put_away(notifier, &o.remove(0));
        }
        o.len() < before
    })
}

/// Off the screen, into the notification center.
fn put_away(notifier: &ToastNotifier, x: &Open) {
    let _ = notifier.Hide(&x.toast);
    let _ = load(&x.kept).and_then(|t| {
        t.SetSuppressPopup(true)?;
        notifier.Show(&t)
    });
}

/// The helper ends, and nobody would hear a click on Snooze any more: what's still on the screen
/// moves to the notification center. `forget`: nothing stays there either.
pub fn leave(forget: bool) {
    let id = HSTRING::from(AUMID);
    let open = OPEN.with(|o| std::mem::take(&mut *o.borrow_mut()));
    if forget {
        let _ = ToastNotificationManager::History().and_then(|h| h.ClearWithId(&id));
    } else if let Ok(n) = ToastNotificationManager::CreateToastNotifierWithId(&id) {
        open.iter().filter(|x| !x.gone.load(Ordering::Relaxed)).for_each(|x| put_away(&n, x));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::local_at;

    #[test]
    fn the_xml() {
        let now = local_at(chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(), 590);
        let moment = Moment::Starts { start: now + chrono::Duration::minutes(10), end: now + chrono::Duration::minutes(70) };
        let c = Content {
            about: "cal|1".into(),
            title: "Q&A <b>\"5'\"".into(),
            moment,
            body: "10:00 – 11:00\nRoom 1\nmore".into(),
            join: Some("https://meet.google.com/a?b=1&c=2".into()),
            color: [0; 3],
            reminder: true,
        };
        let x = xml(&c, now, 7, true, false);
        assert!(x.contains("<text>Q&amp;A &lt;b&gt;&quot;5&apos;&quot;</text><text>In 10 min · 10:00 – 11:00</text><text>Room 1</text></binding>"), "{x}");
        assert!(x.contains(r#"launch="gcalrs:show/2026-12-08/cal/1""#), "{x}");
        assert!(x.contains(r#"scenario="reminder""#) && x.contains(r#"defaultInput="7""#) && x.contains(r#"arguments="https://meet.google.com/a?b=1&amp;c=2" content="Join""#));
        assert!(x.contains(r#"<selection id="start" content="Until it starts"/><selection id="1" content="1 minute"/><selection id="7" content="7 minutes"/>"#), "{x}");
        assert!(x.contains(r#"<action activationType="foreground" arguments="snooze" hint-inputId="snoozeTime" content="Snooze"/>"#));
        // it was snoozed: that isn't said
        let again = Content { body: format!("10:00 – 11:00\n{}10:05", crate::popup::SNOOZED_UNTIL), ..c.clone() };
        assert!(!xml(&again, now, 5, true, false).contains("Snoozed"));
        // only a test: Windows does it itself
        let test = xml(&Content { about: String::new(), ..c.clone() }, now, 5, true, false);
        assert!(test.contains(r#"activationType="system" arguments="snooze" hint-inputId="snoozeTime" content="""#) && !test.contains("Until"), "{test}");
        // the one for the notification center: the same text and time, but it's not in the way
        let k = xml(&c, now, 7, false, true);
        assert!(k.contains("In 10 min · 10:00 – 11:00") && k.contains(&format!(r#"displayTimestamp="{}""#, now.to_utc().format("%Y-%m-%dT%H:%M:%SZ"))), "{k}");
        assert!(!k.contains("scenario") && !k.contains("snooze") && k.contains(r#"silent="true""#));
        // a link that isn't one adds no button
        let bad = Content { join: Some("file:///C:/x.exe".into()), ..c.clone() };
        assert!(!xml(&bad, now, 5, true, false).contains("Join"));
        // a task's card opens by its name; a test only opens the calendar
        let task = Content { about: "task|l|Q&A|2026-12-08".into(), title: "Q&A".into(), moment: Moment::Task(now), ..c.clone() };
        assert!(xml(&task, now, 5, true, false).contains("launch=\"gcalrs:show/2026-12-08/__tasks/r%7C%7C2026-12-08%7CQ%26A\""));
        assert!(test.contains(r#"launch="gcalrs:open""#));
        // Windows can read them all
        let info = Content { reminder: false, moment: Moment::Said, ..c };
        for x in [x, k, test, xml(&info, now, 5, false, false), xml(&task, now, 5, true, false)] {
            load(&x).unwrap_or_else(|e| panic!("{e}: {x}"));
        }
    }

    #[test]
    fn how_long_to_snooze() {
        let all = |default, start| choices(default, start).iter().map(|c| c.map_or("start".into(), |m| m.to_string())).collect::<Vec<_>>().join(" ");
        assert_eq!(all(5, None), "1 5 10 30 60");
        assert_eq!((all(3, None).as_str(), all(120, None).as_str()), ("3 5 10 30 60", "1 5 10 30 120"));
        // it starts in 10 minutes, or in a day
        assert_eq!((all(5, Some(10)).as_str(), all(5, Some(1440)).as_str()), ("start 1 5 10 30", "start 5 10 30 60"));
        // the default stays, wherever it is
        assert_eq!((all(60, Some(10)).as_str(), all(1, Some(1440)).as_str()), ("start 1 5 10 60", "start 1 10 30 60"));
        for d in crate::config::SNOOZE_MINUTES {
            for start in [None, Some(2), Some(45), Some(100_000)] {
                let v = choices(d, start);
                assert!(v.len() == 5 && v.contains(&Some(d)) && v.contains(&None) == start.is_some(), "{d} {start:?}: {v:?}");
            }
        }
    }

    #[test]
    fn when_it_comes_back() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let (now, start) = (local_at(day, 590), local_at(day, 600));
        let c = Content { about: "cal|1".into(), title: "Call".into(), moment: Moment::Starts { start, end: start }, body: String::new(), join: None, color: [0; 3], reminder: true };
        let at = |chosen: &str, now| back(&c, chosen, now, 5).format("%H:%M").to_string();
        assert_eq!((at("10", now), at("60", now), at("start", now)), ("10:00".into(), "10:50".into(), "10:00".into()));
        // it was on the screen until after the start; Windows doesn't say what was chosen
        assert_eq!((at("start", start), at("", now)), ("10:05".into(), "09:55".into()));
    }
}
