//! Background reminders: `gcal.exe --background`.
//!
//! A tiny headless process (no window, no egui, no renderer) that keeps a tray icon,
//! syncs the next two days of events every few minutes, and pops Windows notifications
//! when an event's reminder is due. It is registered under HKCU\...\Run so it starts with
//! Windows, which means reminders arrive even when the calendar window isn't open.
//! The main app turns it on/off from Settings; the tray menu can pause it or turn it off.
//! It also shows the today widget (`widget.rs`), if that's switched on.

use crate::api::{Api, NEED_SCOPE, NO_CONNECTION, passes};
use crate::auth;
use crate::birthdays;
use crate::config::{self, NotifySound, NotifyStyle, Settings};
use crate::handoff::Wanted;
use crate::model::{Calendar, Event, fmt_time, fmt_time_range, local_at, local_midnight};
use crate::tasks::{self, GTask, Metas, SchedTask, TASKS_CAL, TaskList};
use crate::taskui::{DONE, TaskRef, task_events, task_ref};
use crate::widget;
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_LARGE_ICON, NIIF_NOSOUND,
    NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "gcal-rs-notifier";
const WM_TRAY: u32 = WM_APP + 1;
/// Something has changed here, or Google has answered.
const WM_NEWS: u32 = WM_APP + 2;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "gcal-rs notifications";
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

const CMD_OPEN: usize = 1;
const CMD_PAUSE: usize = 2;
const CMD_SWITCH: usize = 3;
const CMD_QUIT: usize = 4;
const CMD_SYNC: usize = 5;
const CMD_PAUSE_DAY: usize = 6;
const CMD_WIDGET: usize = 7;

const TASK_COLOR: [u8; 3] = [0x1a, 0x73, 0xe8];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let v: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    dst[..v.len()].copy_from_slice(&v);
    dst[v.len()] = 0;
}

fn find_agent() -> HWND {
    if cfg!(test) {
        return std::ptr::null_mut(); // (the one the user runs stays out of it)
    }
    let class = wide(CLASS);
    unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) }
}

pub fn agent_running() -> bool {
    !find_agent().is_null()
}

pub fn start_agent() {
    if !agent_running() {
        crate::outside::start_self(&["--background"]);
    }
}

pub fn stop_agent() {
    let h = find_agent();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
}

/// Ask a running agent to re-sync now (e.g. after the user edited an event).
pub fn poke_agent() {
    let h = find_agent();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_COMMAND, CMD_SYNC, 0) };
    }
}

/// Ask it to look at the settings now, and at what it knows.
pub fn tell_agent() {
    let h = find_agent();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_NEWS, 0, 0) };
    }
}

pub fn set_autostart(enable: bool) {
    if cfg!(test) {
        return;
    }
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    unsafe {
        if enable {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd = wide(&format!("\"{}\" --background", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                cmd.as_ptr() as *const _,
                (cmd.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

/// Shows a sample reminder in the chosen style, so the user can see what notifications look like.
pub fn test_notification() {
    let s = Settings::load();
    let now = Local::now();
    let start = now + Duration::minutes(10);
    let mut c = Content {
        title: "Test reminder".into(),
        moment: Moment::Starts { start, end: start },
        body: format!("{}\nThis is how reminders will look", fmt_time(&start, s.use_24h)),
        join: Some("https://meet.google.com/".into()),
        color: [0x03, 0x9b, 0xe5],
        reminder: true,
        ..info("", "")
    };
    if s.notify_style == NotifyStyle::Popup {
        crate::popup::dpi_aware();
        crate::popup::show(c, &s, s.notify_sound);
        crate::popup::run_until_closed();
        return;
    }
    crate::toast::register();
    let system_sound = s.notify_sound && s.notify_sound_kind == NotifySound::Windows;
    c.join = None;
    if let Err(e) = crate::toast::show(&[c], now, s.snooze_minutes, system_sound) {
        eprintln!("toast failed: {e}");
    }
    if s.notify_sound && !system_sound {
        crate::sound::play(&s, false);
        // keep the process alive while the sound plays
        let start = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(300));
        while crate::sound::playing() && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        crate::sound::stop();
    }
}

/// Whether the helper is needed: notifications on, the today widget on, or tasks waiting to be added
/// to Google Tasks.
pub fn wanted(settings: &Settings) -> bool {
    settings.notifications || widget::Saved::load().on || !tasks::load_schedule().is_empty()
}

/// Start or stop the background helper (autostart + running process). `notifications` is the
/// user's setting; the helper still runs without it for the widget and while tasks wait.
pub fn apply(notifications: bool) {
    // (one after the other, when it's switched off and on again right away)
    static BUSY: Mutex<()> = Mutex::new(());
    let _busy = BUSY.lock();
    let mut s = Settings::load();
    s.notifications = notifications;
    let enabled = wanted(&s);
    set_autostart(enabled);
    if enabled {
        start_agent();
        poke_agent();
    } else {
        stop_agent();
        // (until it's gone, or starting it again would find this one)
        for _ in 0..50 {
            if !agent_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

// ------------------------------------------------------------------ what they say

/// How a notification's text begins. That depends on when it's shown, not on when the event was
/// read.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Moment {
    /// "In 10 min", "Now": for an event from `start` to `end`.
    Starts { start: DateTime<Local>, end: DateTime<Local> },
    /// "Time's up": it's the one for the end of an event.
    Over,
    /// "Today", "Tomorrow": an all-day event that begins on this day.
    Day(NaiveDate),
    /// A task for this time.
    Task(DateTime<Local>),
    /// Nothing, the text says it all.
    Said,
}

/// A notification, in whichever style.
#[derive(Clone, Serialize, Deserialize)]
pub struct Content {
    /// The event or task it's about (or nothing). A newer one takes the place of an older one
    /// about the same.
    pub about: String,
    pub title: String,
    pub moment: Moment,
    /// The text after what `moment` says.
    pub body: String,
    /// Video-call link: adds a "Join" button.
    pub join: Option<String>,
    /// The event's (or calendar's) color.
    pub color: [u8; 3],
    /// A reminder (Snooze + Dismiss) rather than an info message (Dismiss only).
    pub reminder: bool,
}

impl Content {
    /// The lines under the title, when it's shown at `now`.
    pub fn lines(&self, now: DateTime<Local>) -> Vec<String> {
        let near = |d: NaiveDate| match (d - now.date_naive()).num_days() {
            -1 => Some("Yesterday"),
            0 => Some("Today"),
            1 => Some("Tomorrow"),
            _ => None,
        };
        let begin = match self.moment {
            Moment::Said => String::new(),
            Moment::Over => "Time's up · ".into(),
            Moment::Day(d) => near(d).map_or_else(|| d.format("%A, %B %-d").to_string(), String::from),
            Moment::Task(at) => match at.date_naive() {
                d if d == now.date_naive() => "Task · ".into(),
                d => format!("Task · {} · ", near(d).map_or_else(|| d.format("%a, %b %-d").to_string(), String::from)),
            },
            Moment::Starts { start, end } => {
                // (they come a few seconds late, so "in 10 minutes" is 9:55 by then)
                let mins = ((start - now).num_seconds() as f64 / 60.0).round() as i64;
                match mins {
                    ..=0 if end > start && end <= now => "Ended · ".into(),
                    ..=0 => "Now · ".into(),
                    1..=59 => format!("In {mins} min · "),
                    _ => match near(start.date_naive()) {
                        Some(day) => format!("{day} · "),
                        // (a weekday is enough for the next days)
                        None if start - now < Duration::days(6) => start.format("%A · ").to_string(),
                        None => start.format("%a, %b %-d · ").to_string(),
                    },
                }
            }
        };
        (begin + &self.body).lines().map(String::from).collect()
    }

    /// The event or task it's about, for the calendar to show it.
    pub fn wanted(&self) -> Option<Wanted> {
        let day = match self.moment {
            Moment::Starts { start: t, .. } | Moment::Task(t) => t.date_naive(),
            Moment::Day(d) => d,
            Moment::Over | Moment::Said => crate::model::right_now().date_naive(),
        };
        match self.about.split_once('|')? {
            ("task", _) => Some(Wanted::task(&self.title, day)),
            (cal, id) => Some(Wanted { key: (cal.into(), id.into()), day }),
        }
    }

    /// When the event starts, if that takes a while.
    pub fn starts_later(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        match self.moment {
            Moment::Starts { start, .. } if start - now >= Duration::minutes(2) => Some(start),
            _ => None,
        }
    }
}

fn info(title: &str, msg: &str) -> Content {
    Content { about: String::new(), title: title.into(), moment: Moment::Said, body: msg.into(), join: None, color: TASK_COLOR, reminder: false }
}

// ------------------------------------------------------------------ agent

#[derive(Clone, Serialize, Deserialize)]
struct Due {
    key: String,
    at: DateTime<Local>,
    what: Content,
}

impl Due {
    /// When what it's about begins.
    fn begins(&self) -> DateTime<Local> {
        match self.what.moment {
            Moment::Starts { start: t, .. } | Moment::Task(t) => t,
            Moment::Day(d) => local_midnight(d),
            Moment::Over | Moment::Said => self.at,
        }
    }

    /// It couldn't be shown at its time: whether it's still worth knowing.
    fn matters(&self, now: DateTime<Local>) -> bool {
        match self.what.moment {
            Moment::Starts { start, end } => now < end.max(start + Duration::minutes(30)),
            Moment::Day(d) => now.date_naive() <= d,
            Moment::Task(at) => now.date_naive() == at.date_naive(),
            Moment::Over | Moment::Said => now - self.at < LATE,
        }
    }
}

/// How late one is shown in any case.
const LATE: Duration = Duration::minutes(15);

/// What a look at Google found.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Found {
    dues: Vec<Due>,
    /// The events of the next two days, for the tray icon: from when to when, and their titles.
    soon: Vec<(DateTime<Local>, DateTime<Local>, String)>,
    /// What's on today and in the next two days, for the widget.
    #[serde(default)]
    items: Vec<widget::Item>,
    /// When that look began, if everything could be read.
    #[serde(skip)]
    read: Option<DateTime<Local>>,
}

impl Found {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("upcoming.json")
    }

    /// Keeps it, for the next time the PC starts without a connection. `last`: what's kept.
    fn save(&self, last: &mut String) {
        if let Some(s) = serde_json::to_string(self).ok().filter(|s| s != last) {
            config::write_atomic(&Self::path(), s.clone());
            *last = s;
        }
    }

    fn load() -> Found {
        config::read_json(&Self::path()).ok().flatten().unwrap_or_default()
    }

    /// Whether a snoozed reminder is still right when it comes back: the event or task may have been
    /// moved, deleted or done since then. (`waiting`: the tasks that wait here for their time.)
    fn still(&self, c: &Content, waiting: &[SchedTask], now: DateTime<Local>) -> bool {
        if self.read.is_none() {
            return true;
        }
        match c.moment {
            // (one that's over isn't in that list for long)
            Moment::Starts { start, end } if end.max(start) > now => {}
            Moment::Day(d) if d >= now.date_naive() => {}
            Moment::Task(at) if at.date_naive() == now.date_naive() => {
                // (its list may have another name since it got to Google)
                let name = |about: &str| about.splitn(3, '|').nth(2).map(String::from);
                let there = self.dues.iter().any(|d| d.what.moment == c.moment && name(&d.what.about) == name(&c.about));
                return there || waiting.iter().any(|t| t.title.trim() == c.title);
            }
            _ => return true,
        }
        self.dues.iter().any(|d| d.what.about == c.about && d.what.moment == c.moment)
    }
}

/// Forgets what's coming, and which reminders were shown (someone signed out).
pub fn forget() {
    for f in [Found::path(), Watch::path(), crate::popup::snoozed_path(), left_path()] {
        let _ = std::fs::remove_file(f);
    }
}

/// Nobody is signed in here any more. (If the sign-in has only expired, what's coming is still known.)
fn signed_out() -> bool {
    auth::stored_refresh_token().is_none() && !Found::path().exists()
}

fn left_path() -> std::path::PathBuf {
    config::data_dir().join("left.json")
}

/// The helper ends, and these reminders were on the screen or still waiting: they come back when it
/// starts again.
fn leave(mut v: Vec<Content>, now: DateTime<Local>) {
    v.retain(|c| c.reminder);
    match serde_json::to_string(&(now, &v)) {
        Ok(s) if !v.is_empty() => config::write_atomic(&left_path(), s),
        _ => _ = std::fs::remove_file(left_path()),
    }
}

/// Those that were left like that, unless they're long over.
fn left(now: DateTime<Local>) -> Vec<Content> {
    let read = config::read_json::<(DateTime<Local>, Vec<Content>)>(&left_path()).ok().flatten();
    let _ = std::fs::remove_file(left_path());
    let Some((at, v)) = read else { return vec![] };
    let matters = |c: &Content| now - at < LATE || Due { key: String::new(), at, what: c.clone() }.matters(now);
    v.into_iter().filter(matters).collect()
}

/// Every few minutes (in seconds) it looks what's new.
const LOOK: u64 = 4 * 60;

/// Its looks at Google.
#[derive(Default)]
struct Looks {
    last: Option<Instant>,
    /// How many seconds later it looks again.
    every: u64,
    /// When it last looked far ahead, and for how many seconds that's enough.
    far: Option<(Instant, u64)>,
    /// So many in a row didn't find everything.
    failed: u32,
    /// What's kept in the file.
    kept: String,
}

impl Looks {
    fn due(&self) -> bool {
        self.last.is_none_or(|t| t.elapsed().as_secs() >= self.every)
    }

    /// Much may have changed: looks again right away.
    fn soon(&mut self) {
        (self.last, self.failed) = (None, 0);
    }

    /// `waiting`: the tasks that wait here for their time, if the widget shows today's tasks.
    fn look(&mut self, g: &impl Source, s: &Settings, metas: &Metas, waiting: Option<&[SchedTask]>, shared: &Shared, now: DateTime<Local>) {
        let far = self.far.is_none_or(|(t, wait)| t.elapsed().as_secs() >= if self.last.is_none() { wait.min(300) } else { wait });
        self.last = Some(Instant::now());
        let old = shared.found.lock().unwrap().clone();
        (self.every, self.failed) = (LOOK, self.failed + 1);
        match collect(g, s, &old, metas, waiting, now, far) {
            Ok(f) => {
                let whole = f.read.is_some();
                *shared.seen.lock().unwrap() = Some(now);
                if far {
                    self.far = Some((Instant::now(), if whole { 3600 } else { 600 }));
                }
                if whole {
                    self.failed = 0;
                    f.save(&mut self.kept);
                } else {
                    self.every = 30 << self.failed.min(3);
                }
                *shared.found.lock().unwrap() = f;
                shared.show_ticks();
                *shared.error.lock().unwrap() = None;
            }
            Err(e) if needs_user(&e) => *shared.error.lock().unwrap() = Some(e),
            // (that costs nothing)
            Err(e) if e.starts_with(NO_CONNECTION) => {
                self.every = 30;
                // the PC was started without a connection: what was known before that
                let mut f = shared.found.lock().unwrap();
                if f.dues.is_empty() && f.soon.is_empty() {
                    *f = Found::load();
                }
            }
            Err(_) => self.every = 30 << self.failed.min(3),
        }
    }
}

#[derive(Default)]
struct Shared {
    found: Mutex<Found>,
    /// When Google last answered.
    seen: Mutex<Option<DateTime<Local>>>,
    /// Something only the user can do anything about.
    error: Mutex<Option<String>>,
    /// Tasks whose time has come, to announce.
    created: Mutex<Vec<Due>>,
    /// Reminders that came already, by the names they have since then.
    told: Mutex<Vec<String>>,
    /// Clicks on tasks in the widget that Google has to be told about.
    ticks: Mutex<Vec<Tick>>,
    /// Why that didn't work, and when.
    trouble: Mutex<Option<(&'static str, Instant)>>,
}

/// A task was ticked off in the widget (or it isn't done after all).
#[derive(Clone)]
struct Tick {
    /// Its item there.
    item: String,
    /// What Google has.
    was: bool,
    now: bool,
}

impl Shared {
    /// Shows a task as done, or not.
    fn mark(&self, item: &str, done: bool) {
        self.found.lock().unwrap().items.iter_mut().filter(|i| i.id == item).for_each(|i| i.done = done);
    }

    fn tick(&self, item: &str, done: bool) {
        {
            let mut v = self.ticks.lock().unwrap();
            match v.iter_mut().find(|t| t.item == item) {
                Some(t) => t.now = done,
                None => v.push(Tick { item: item.into(), was: !done, now: done }),
            }
            v.retain(|t| t.now != t.was);
        }
        *self.trouble.lock().unwrap() = None;
        self.mark(item, done);
    }

    /// What Google said may be from before those clicks.
    fn show_ticks(&self) {
        let v = self.ticks.lock().unwrap().clone();
        v.iter().for_each(|t| self.mark(&t.item, t.now));
    }

    fn announce(&self, d: Due) {
        let mut v = self.created.lock().unwrap();
        if v.iter().all(|x| x.key != d.key) {
            v.push(d);
        }
    }
}

/// Which reminders were shown, and when it couldn't show any.
#[derive(Default)]
struct Watch {
    /// Those that were shown, and when.
    shown: HashMap<String, i64>,
    /// When it last looked at the clock.
    last: Option<DateTime<Local>>,
    /// From when to when it didn't: the PC was off or asleep, or notifications were paused.
    missed: Vec<(DateTime<Local>, DateTime<Local>)>,
    saved: Option<DateTime<Local>>,
}

/// Where the time it last looked is kept, among the reminders that were shown.
const LAST: &str = "";

impl Watch {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("notified.json")
    }

    fn load() -> Watch {
        let mut shown: HashMap<String, i64> = config::read_json(&Self::path()).ok().flatten().unwrap_or_default();
        let last = shown.remove(LAST).and_then(|t| DateTime::from_timestamp(t, 0)).map(|t| t.with_timezone(&Local));
        Watch { shown, last, ..Default::default() }
    }

    fn save(&mut self, now: DateTime<Local>) {
        // (the earliest reminders come four weeks before)
        let cutoff = (now - Duration::days(35)).timestamp();
        self.shown.retain(|_, t| *t > cutoff);
        let mut all = self.shown.clone();
        all.extend(self.last.map(|t| (LAST.to_string(), t.timestamp())));
        if let Ok(s) = serde_json::to_string(&all) {
            config::write_atomic(&Self::path(), s);
        }
        self.saved = Some(now);
    }

    /// Looks at the clock. True if it didn't for a while.
    fn look(&mut self, now: DateTime<Local>) -> bool {
        let since = self.last.replace(now).filter(|t| now - *t > Duration::seconds(90));
        self.missed.extend(since.map(|t| (t, now)));
        since.is_some()
    }

    /// The ones to show now. Those it missed come later if they still matter. (Others that late were
    /// never due: their event is newer.)
    fn due(&mut self, f: &Found, now: DateTime<Local>) -> Vec<Due> {
        // what was missed may have changed since then, so it waits for a new look at Google
        let news = |to: DateTime<Local>| f.read.is_some_and(|r| r >= to);
        let ready = |to: DateTime<Local>| news(to) || now - to > Duration::minutes(2);
        let missed = |d: &Due| self.missed.iter().any(|(from, to)| *from < d.at && d.at <= *to && ready(*to));
        let come = |d: &&Due| d.at <= now && !self.shown.contains_key(&d.key) && (now - d.at < LATE || missed(d) && d.matters(now));
        let v: Vec<Due> = f.dues.iter().filter(come).cloned().collect();
        self.shown.extend(v.iter().map(|d| (d.key.clone(), now.timestamp())));
        self.missed.retain(|(_, to)| !news(*to) && now - *to < Duration::days(1));
        v
    }
}

struct Agent {
    hwnd: HWND,
    icon: HICON,
    /// Larger copy for notification balloons.
    big: HICON,
    shared: Arc<Shared>,
    wake: mpsc::Sender<()>,
    watch: Watch,
    queue: VecDeque<Due>,
    /// What was on the screen when it ended last time.
    left: Vec<Content>,
    started: Instant,
    paused_until: Option<DateTime<Local>>,
    /// What the tray icon says.
    tip: String,
    reauth_shown: bool,
    taskbar_created: u32,
}

impl Agent {
    fn paused(&self) -> bool {
        self.paused_until.is_some_and(|t| Local::now() < t)
    }
}

thread_local! {
    static AGENT: RefCell<Option<Agent>> = const { RefCell::new(None) };
}

/// Where reminders come from: Google (or something pretending to be, in tests).
trait Source {
    fn calendars(&self) -> Result<Vec<Calendar>, String>;
    fn events(&self, cal: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String>;
    fn task_lists(&self) -> Result<Vec<TaskList>, String>;
    fn tasks(&self, list: &str) -> Result<Vec<GTask>, String>;
}

impl Source for Api {
    fn calendars(&self) -> Result<Vec<Calendar>, String> {
        self.calendars()
    }
    fn events(&self, cal: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
        self.events(cal, min, max)
    }
    fn task_lists(&self) -> Result<Vec<TaskList>, String> {
        self.task_lists()
    }
    fn tasks(&self, list: &str) -> Result<Vec<GTask>, String> {
        self.tasks(list)
    }
}

/// How far ahead it looks every few minutes, and now and then: Google allows reminders up to four
/// weeks before an event.
const NEAR: Duration = Duration::days(2);
const FAR: Duration = Duration::days(29);

/// Only the user can do something about it.
fn needs_user(e: &str) -> bool {
    e == auth::REAUTH || e == NEED_SCOPE
}

/// The reminders that come soon, and what's on today, from every visible calendar. What can't be read
/// right now stays the way it was (`old`). `waiting`: today's tasks, too, with these that aren't at
/// Google yet. `far`: also reminders for events that are further away.
fn collect(g: &impl Source, s: &Settings, old: &Found, metas: &Metas, waiting: Option<&[SchedTask]>, now: DateTime<Local>, far: bool) -> Result<Found, String> {
    let (near, today) = (now + NEAR, now.date_naive());
    let min = (now - Duration::hours(1)).min(local_midnight(today)).to_utc();
    let max = if far { now + FAR } else { near }.to_utc();
    let mut f = Found { read: Some(now), ..Default::default() };
    let mut cals = g.calendars()?;
    birthdays::paint(&mut cals, s.birthdays_color);
    for c in &cals {
        if !s.cal_visible.get(&c.id).copied().unwrap_or(c.selected) {
            continue;
        }
        let was = old.dues.iter().filter(|d| d.what.about.strip_prefix(&c.id).is_some_and(|r| r.starts_with('|'))).cloned();
        match g.events(&c.id, min, max) {
            Ok(mut events) => {
                birthdays::apart(&cals, &mut events);
                for ev in events {
                    if ev.start < near && !ev.declined() {
                        if !ev.all_day {
                            f.soon.push((ev.start, ev.end, ev.title_or_default()));
                        }
                        // (where someone works isn't something to do)
                        if ev.event_type != "workingLocation" {
                            f.items.push(widget::Item::new(&ev, color_of(&ev, c)));
                        }
                    }
                    f.dues.extend(dues_of(&ev, c, s));
                }
                if !far {
                    f.dues.extend(was.filter(|d| d.begins() >= near));
                }
            }
            Err(e) if e == auth::REAUTH => return Err(e),
            Err(e) => {
                f.read = f.read.filter(|_| !passes(&e));
                f.dues.extend(was);
                f.items.extend(old.items.iter().filter(|i| i.cal == c.id).cloned());
            }
        }
    }
    // tasks: those with a time (which this app remembers; Google doesn't share it), or all of them
    if waiting.is_some() || metas.values().any(|m| m.minute.is_some()) {
        let lists = g.task_lists();
        let (mut all, mut read, mut busy) = (vec![], HashSet::new(), lists.as_ref().is_err_and(|e| passes(e)));
        for l in lists.iter().flatten() {
            match g.tasks(&l.id) {
                Ok(t) => {
                    all.extend(t);
                    read.insert(l.id.clone());
                }
                Err(e) => busy |= passes(&e),
            }
        }
        let days = (today, today + Duration::days(1));
        // (one that waits here isn't in any list there)
        let known = |id: &str| id.starts_with("s|") || id.split('|').nth(1).is_some_and(|l| read.contains(l));
        let shown = waiting.filter(|_| s.cal_visible.get(TASKS_CAL) != Some(&false));
        if busy {
            f.read = None;
            let list = |d: &Due| d.key.strip_prefix("task|").and_then(|k| k.split('|').next()).map(String::from);
            f.dues.extend(old.dues.iter().filter(|d| list(d).is_some_and(|l| !read.contains(&l))).cloned());
            f.items.extend(old.items.iter().filter(|i| shown.is_some() && i.cal == TASKS_CAL && !known(&i.id)).cloned());
        }
        for (list, title, d, minute) in tasks::timed_occurrences(metas, &all, days.0, days.1) {
            if read.contains(&list) {
                f.dues.push(task_due(&list, &title, d, minute, s.use_24h));
            }
        }
        if let Some(waiting) = shown {
            let color = s.tasks_color.unwrap_or(TASK_COLOR);
            // (of those that are done, only today's)
            let last = |ev: &Event| if ev.event_type == DONE { days.0 } else { days.1 };
            let soon = |ev: &Event| days.0 <= ev.start_date() && ev.start_date() <= last(ev) && known(&ev.id);
            f.items.extend(task_events(&all, metas, waiting, today, days).iter().filter(|ev| soon(ev)).map(|ev| widget::Item::new(ev, color)));
        }
    }
    // (one that goes on into the days further away was found twice)
    let mut seen = HashSet::new();
    f.dues.retain(|d| (d.at < near || d.begins() < near) && seen.insert(d.key.clone()));
    in_order(&mut f.dues);
    Ok(f)
}

/// The reminder of a task, at its time.
fn task_due(list: &str, title: &str, d: NaiveDate, minute: u32, h24: bool) -> Due {
    let at = local_at(d, minute as i64);
    let about = format!("task|{list}|{title}|{d}");
    let title = if title.is_empty() { "(No title)" } else { title };
    Due { key: format!("{about}|{minute}"), at, what: Content { about, moment: Moment::Task(at), reminder: true, ..info(title, &fmt_time(&at, h24)) } }
}

/// By time. At the same time: first what ends, then what starts, then what starts later.
fn in_order(v: &mut [Due]) {
    v.sort_by_key(|d| {
        let place = match d.what.moment {
            Moment::Over => 0,
            Moment::Starts { start, .. } if start <= d.at => 1,
            _ => 2,
        };
        (d.at, place)
    });
}

/// What to show next: one at a time, so there's time to look at each. But when one event ends just
/// as another one starts, that's one moment, and both come together.
fn next(queue: &mut VecDeque<Due>) -> Vec<Due> {
    let mut v: Vec<Due> = vec![];
    while let Some(d) = queue.front() {
        // (several waited, for a full-screen game to end, say: only the last one about an event)
        let outdated = queue.iter().skip(1).any(|n| n.what.about == d.what.about);
        if !outdated {
            match v.first() {
                None => {}
                Some(f) if v.len() == 1 && f.at == d.at && f.what.moment == Moment::Over && matches!(d.what.moment, Moment::Starts { .. }) => {}
                _ => break,
            }
        }
        v.extend(queue.pop_front().filter(|_| !outdated));
    }
    v
}

/// An event's own color, or its calendar's.
fn color_of(ev: &Event, c: &Calendar) -> [u8; 3] {
    ev.color_id.as_deref().and_then(crate::model::event_color).map_or(c.color, |c| [c.r(), c.g(), c.b()])
}

/// An event's notifications.
fn dues_of(ev: &Event, c: &Calendar, s: &Settings) -> Vec<Due> {
    if ev.declined() {
        return vec![];
    }
    let rems = match (ev.use_default_reminders, ev.all_day) {
        (true, true) => &[][..],
        (true, false) => &c.default_reminders,
        (false, _) => &ev.reminders,
    };
    let mut before: Vec<i64> = rems.iter().filter(|r| r.method == "popup").map(|r| r.minutes).collect();
    // (where someone works isn't something that starts or ends)
    let every = !ev.all_day && ev.event_type != "workingLocation";
    if s.notify_every_start && every {
        before.push(0);
    }
    before.sort_unstable();
    before.dedup();
    let place = if ev.location.is_empty() { String::new() } else { format!("\n{}", ev.location) };
    let about = format!("{}|{}", ev.cal_id, ev.id);
    let due = |key: String, at, moment, when: String| Due {
        key: format!("{about}|{key}"),
        at,
        what: Content {
            about: about.clone(),
            title: ev.title_or_default(),
            moment,
            body: when + &place,
            join: ev.meet.clone().filter(|m| moment != Moment::Over && crate::model::is_web_link(m)),
            color: color_of(ev, c),
            reminder: true,
        },
    };
    let hours = fmt_time_range(&ev.start, &ev.end, s.use_24h);
    let start = ev.start.timestamp();
    let mut v: Vec<Due> = before
        .iter()
        .map(|m| {
            let at = ev.start - Duration::minutes(*m);
            if ev.all_day {
                due(format!("{start}|{m}"), at, Moment::Day(ev.start_date()), String::new())
            } else {
                due(format!("{start}|{m}"), at, Moment::Starts { start: ev.start, end: ev.end }, hours.clone())
            }
        })
        .collect();
    if !ev.all_day && ev.end > ev.start && (ev.notify_end || s.notify_every_end && every) {
        v.push(due(format!("{}|end", ev.end.timestamp()), ev.end, Moment::Over, hours));
    }
    v
}

/// Opens the calendar, and maybe an event in it.
pub(crate) fn open_app(what: Option<&Wanted>) {
    // one click can produce several "open" messages; start the app only once per second
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if let Ok(mut last) = LAST.lock() {
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1)) {
            return;
        }
        *last = Some(Instant::now());
    }
    // (someone clicked here, so the calendar may come to the front)
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let link = what.map(Wanted::link);
    crate::outside::start_self(link.as_deref().as_slice());
}

/// A click on a task's circle in the widget. That shows at once, and then Google is told.
pub(crate) fn tick_off(item: &str, done: bool) {
    AGENT.with(|a| {
        if let Ok(a) = a.try_borrow()
            && let Some(a) = a.as_ref()
        {
            a.shared.tick(item, done);
            let _ = a.wake.send(()); // (it also looks again: a task that's done needs no reminder)
        }
    });
    tell_agent();
}

/// Tells Google about those clicks.
fn send_ticks(shared: &Shared, patch: impl Fn(&str, &str, &Value) -> Result<(), String>) {
    let next = || Some(shared.ticks.lock().unwrap()).filter(|v| !v.is_empty()).map(|mut v| v.remove(0));
    while let Some(t) = next() {
        let Some(TaskRef::Google { list, id }) = task_ref(&t.item) else { continue };
        let task = |done: bool| GTask { done, ..Default::default() };
        let sent = patch(&list, &id, &tasks::differences(&task(t.was), &task(t.now)));
        let has = if sent.is_ok() { t.now } else { t.was };
        let again = {
            // (clicked again meanwhile)
            let mut v = shared.ticks.lock().unwrap();
            let again = v.iter_mut().find(|x| x.item == t.item).map(|x| x.was = has).is_some();
            v.retain(|x| x.now != x.was);
            again
        };
        if !again {
            shared.mark(&t.item, has);
        }
        match sent {
            Ok(()) => crate::handoff::tell_about_tasks(),
            Err(e) if e == auth::REAUTH => {} // (it says that anyway)
            Err(e) => {
                let why = if e.starts_with(NO_CONNECTION) { "No connection, so that isn't saved" } else { "Google didn't save that. Try again" };
                *shared.trouble.lock().unwrap() = Some((why, Instant::now()));
            }
        }
        tell_agent();
    }
}

unsafe fn tray_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.hIcon = icon;
    nid
}

unsafe fn add_tray(hwnd: HWND, icon: HICON) {
    unsafe {
        let mut nid = tray_data(hwnd, icon);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        copy_wide(&mut nid.szTip, "Calendar");
        Shell_NotifyIconW(NIM_ADD, &nid);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

/// What the tray icon says: what's on now, and what comes next.
fn tip(f: &Found, paused: Option<DateTime<Local>>, now: DateTime<Local>, h24: bool) -> String {
    if let Some(t) = paused {
        let until = if t.date_naive() == now.date_naive() { fmt_time(&t, h24) } else { "tomorrow".into() };
        return format!("Calendar notifications are paused until {until}");
    }
    let short = |t: &str| if t.chars().count() > 40 { t.chars().take(39).chain(['…']).collect() } else { t.to_string() };
    let mut v = vec![];
    if let Some((_, end, title)) = f.soon.iter().filter(|x| x.0 <= now && x.1 > now).min_by_key(|x| x.1) {
        v.push(format!("Now: {}, until {}", short(title), fmt_time(end, h24)));
    }
    if let Some((start, _, title)) = f.soon.iter().filter(|x| x.0 > now).min_by_key(|x| x.0) {
        let day = match (start.date_naive() - now.date_naive()).num_days() {
            0 => String::new(),
            1 => "tomorrow ".into(),
            _ => start.format("%A ").to_string(),
        };
        v.push(format!("Next: {}, {day}{}", short(title), fmt_time(start, h24)));
    }
    if v.is_empty() { "Calendar".into() } else { v.join("\n") }
}

unsafe fn show_balloon(hwnd: HWND, icon: HICON, title: &str, body: &str, sound: bool) {
    unsafe {
        let mut nid = tray_data(hwnd, icon);
        nid.uFlags = NIF_INFO;
        copy_wide(&mut nid.szInfoTitle, title);
        copy_wide(&mut nid.szInfo, body);
        nid.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | if sound { 0 } else { NIIF_NOSOUND };
        nid.hBalloonIcon = icon;
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// The app icon as an HICON, `size` pixels square, or the tray size when `size` is 0
/// (drawn at that size so the tray icon stays crisp instead of being shrunk).
pub(crate) fn make_icon(size: usize) -> HICON {
    let size = if size == 0 { (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 64) as usize } else { size };
    let (rgba, w, h) = crate::icon::rgba(size);
    let mut bgra = rgba.clone();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let and_mask = vec![0u8; (w as usize).div_ceil(16) * 2 * h as usize]; // rows are WORD-aligned
    unsafe {
        CreateIcon(GetModuleHandleW(std::ptr::null()), w as i32, h as i32, 1, 32, and_mask.as_ptr(), bgra.as_ptr())
    }
}

fn tick(a: &mut Agent) {
    let settings = Settings::load();
    if !wanted(&settings) {
        set_autostart(false);
        unsafe { PostMessageW(a.hwnd, WM_CLOSE, 0, 0) };
        return;
    }
    let error = a.shared.error.lock().unwrap().clone();
    {
        let (found, seen) = (a.shared.found.lock().unwrap(), *a.shared.seen.lock().unwrap());
        let trouble = a.shared.trouble.lock().unwrap().filter(|(_, t)| t.elapsed().as_secs() < 20).map(|x| x.0);
        widget::update(&widget::News { items: &found.items, seen, signed_out: error.as_deref() == Some(auth::REAUTH), trouble }, &settings);
    }
    let now = Local::now();
    a.paused_until = a.paused_until.filter(|t| now < *t);
    let tip = tip(&a.shared.found.lock().unwrap(), a.paused_until, now, settings.use_24h);
    if tip != a.tip {
        unsafe {
            let mut nid = tray_data(a.hwnd, a.icon);
            nid.uFlags = NIF_TIP | NIF_SHOWTIP;
            copy_wide(&mut nid.szTip, &tip);
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        a.tip = tip;
    }
    if a.paused_until.is_some() {
        return; // (it isn't looking at the clock then, see `Watch`)
    }
    // (the widget says it, too)
    let quiet = !settings.notifications && tasks::load_schedule().is_empty();
    match error {
        Some(e) if !a.reauth_shown && !quiet => {
            a.reauth_shown = true;
            let msg = if e == auth::REAUTH {
                "Your Google sign-in expired. Open Calendar to sign in again."
            } else {
                "Open Calendar and click Reconnect so scheduled tasks can be added to Google Tasks."
            };
            notify_user(a, vec![info("Calendar", msg)], &settings);
        }
        None => a.reauth_shown = false,
        _ => {}
    }
    if a.watch.look(now) {
        let _ = a.wake.send(()); // (much may have changed since then)
    }
    let mut new: Vec<Due> = std::mem::take(&mut *a.shared.created.lock().unwrap());
    new.retain(|d| a.watch.shown.insert(d.key.clone(), now.timestamp()).is_none());
    a.watch.shown.extend(std::mem::take(&mut *a.shared.told.lock().unwrap()).into_iter().map(|k| (k, now.timestamp())));
    new.extend(a.watch.due(&a.shared.found.lock().unwrap(), now));
    if !new.is_empty() || a.watch.saved.is_none_or(|t| now - t >= Duration::minutes(10)) {
        a.watch.save(now);
    }
    if settings.notifications {
        a.queue.extend(new);
    }
    let popups = settings.notify_style == NotifyStyle::Popup;
    // hold popups back during full-screen apps, games and presentations
    if popups && settings.popup_wait_fullscreen && crate::popup::fullscreen_busy() {
        return;
    }
    // snoozed ones whose time has come (unless there's a newer one about the same event)
    let mut back = crate::popup::take_snoozed(now);
    // and those that were on the screen before (they may have changed since then, so Google comes first)
    if a.shared.found.lock().unwrap().read.is_some() || a.started.elapsed().as_secs() > 120 {
        back.append(&mut a.left);
    }
    if !back.is_empty() {
        let (f, waiting) = (a.shared.found.lock().unwrap(), tasks::load_schedule());
        back.retain(|c| settings.notifications && a.queue.iter().all(|d| d.what.about != c.about) && f.still(c, &waiting, now));
    }
    for c in back {
        notify_user(a, vec![c], &settings);
    }
    let v: Vec<Content> = next(&mut a.queue).into_iter().map(|d| d.what).collect();
    if !v.is_empty() {
        notify_user(a, v, &settings);
    }
}

/// Shows these together, with one sound: the app's own popups, or modern toasts (with snooze) if
/// Windows allows it, else classic tray balloons.
fn notify_user(a: &Agent, v: Vec<Content>, settings: &Settings) {
    let sound = settings.notify_sound;
    if settings.notify_style == NotifyStyle::Popup {
        for (i, c) in v.into_iter().enumerate() {
            crate::popup::show(c, settings, sound && i == 0);
        }
        return;
    }
    let now = Local::now();
    let system_sound = sound && settings.notify_sound_kind == NotifySound::Windows;
    if crate::toast::show(&v, now, settings.snooze_minutes, system_sound).is_err() {
        for c in &v {
            unsafe { show_balloon(a.hwnd, a.big, &c.title, &c.lines(now).join("\n"), system_sound) };
        }
    }
    if sound && !system_sound {
        crate::sound::play(settings, false);
    }
}

/// How long it can sleep: until the next task that waits here is due, or half a minute.
fn until_next(schedule: &[SchedTask], now: DateTime<Local>) -> std::time::Duration {
    let today = now.date_naive();
    let next = schedule.iter().flat_map(|t| t.pending_between(today, today + Duration::days(1)).into_iter().map(|d| t.at(d))).filter(|at| *at > now).min();
    let most = std::time::Duration::from_secs(30);
    next.and_then(|at| (at - now).to_std().ok()).map_or(most, |t| t.min(most))
}

/// Creates scheduled tasks in Google Tasks once their time has come. `wait`: those Google turned
/// down, and when to try them again.
fn run_schedule(g: &impl tasks::Google, shared: &Shared, wait: &mut HashMap<String, Instant>) {
    let now = Local::now();
    let h24 = Settings::load().use_24h;
    wait.retain(|_, t| *t > Instant::now());
    let due: Vec<(SchedTask, NaiveDate)> = tasks::load_schedule().into_iter().filter_map(|t| t.due_now(now).map(|d| (t, d))).collect();
    // one with a time is a reminder, too: that one comes even if there's no connection right now
    let reminder = |t: &SchedTask, d: NaiveDate| t.minute.map(|m| task_due(&t.list, t.title.trim(), d, m, h24));
    due.iter().filter_map(|(t, d)| reminder(t, *d)).for_each(|r| shared.announce(r));
    for (t, d) in due {
        if wait.contains_key(&t.id) {
            continue;
        }
        let change = |f: &dyn Fn(&mut SchedTask)| {
            tasks::update_schedule(|v| v.iter_mut().filter(|x| x.id == t.id).for_each(f));
        };
        match tasks::add_due(g, &t, d) {
            Ok(g) => {
                tasks::set_task_time(&g, t.minute);
                let at = t.at(d).naive_local();
                change(&|x| {
                    x.last_created = Some(x.last_created.map_or(at, |p| p.max(at)));
                    x.tried = false;
                });
                if let Some(m) = t.minute {
                    // (its list may be another one there: it's the same reminder)
                    shared.told.lock().unwrap().push(task_due(&g.list, g.title.trim(), d, m, h24).key);
                } else {
                    let key = format!("task|{}|{d}", t.id);
                    shared.announce(Due { at: t.at(d), what: Content { about: key.clone(), ..info(&t.title, "Added to Google Tasks · Today") }, key });
                }
            }
            Err(e) if e.starts_with(NO_CONNECTION) => {
                if !t.tried {
                    change(&|x| x.tried = true); // (it may have got there all the same)
                }
                return;
            }
            Err(e) if needs_user(&e) => {
                *shared.error.lock().unwrap() = Some(e);
                return;
            }
            Err(_) => _ = wait.insert(t.id.clone(), Instant::now() + std::time::Duration::from_secs(600)),
        }
    }
}

fn show_menu(hwnd: HWND, paused: bool) {
    unsafe {
        let menu = CreatePopupMenu();
        let line = || AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let add = |id: usize, text: &str| AppendMenuW(menu, MF_STRING, id, wide(text).as_ptr());
        add(CMD_OPEN, "Open Calendar");
        let on = widget::Saved::load().on;
        AppendMenuW(menu, if on { MF_CHECKED } else { MF_STRING }, CMD_WIDGET, wide("Today widget").as_ptr());
        add(CMD_SYNC, "Sync now");
        line();
        if !Settings::load().notifications {
            add(CMD_SWITCH, "Turn on notifications");
        } else {
            if paused {
                add(CMD_PAUSE, "Resume notifications");
            } else {
                add(CMD_PAUSE, "Pause for 1 hour");
                add(CMD_PAUSE_DAY, "Pause until tomorrow");
            }
            add(CMD_SWITCH, "Turn off notifications");
        }
        line();
        add(CMD_QUIT, "Quit until next sign-in");
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Anything that can re-enter this procedure (menus, DestroyWindow) runs after the borrow ends.
    let mut menu: Option<bool> = None;
    let handled = AGENT.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return None };
        let a = guard.as_mut()?;
        match msg {
            WM_TIMER | WM_NEWS => tick(a),
            WM_ENDSESSION | WM_DESTROY => {
                let (on, out, now) = (Settings::load().notifications, signed_out(), Local::now());
                // (those that would come while they're switched off aren't missed)
                if msg == WM_DESTROY && !on {
                    a.watch.last = None;
                }
                if out {
                    forget(); // (what it wrote since then)
                } else {
                    a.watch.save(now);
                }
                if msg == WM_DESTROY || wp != 0 {
                    crate::toast::leave(out);
                    let waiting = a.queue.iter().map(|d| d.what.clone());
                    let v = a.left.iter().cloned().chain(crate::popup::open()).chain(waiting);
                    leave(if on && !out { v.collect() } else { vec![] }, now);
                }
                return None;
            }
            WM_TRAY => match (lp & 0xffff) as u32 {
                // with NOTIFYICON_VERSION_4 a click arrives as NIN_SELECT *and* WM_LBUTTONUP,
                // so only NIN_SELECT counts (handling both opened the window twice)
                NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => open_app(None),
                WM_CONTEXTMENU | WM_RBUTTONUP => menu = Some(a.paused()),
                _ => {}
            },
            WM_COMMAND => match wp & 0xffff {
                CMD_OPEN => open_app(None),
                c @ (CMD_PAUSE | CMD_PAUSE_DAY) => {
                    let now = Local::now();
                    let until = if c == CMD_PAUSE { now + Duration::hours(1) } else { local_midnight(now.date_naive() + Duration::days(1)) };
                    a.paused_until = if a.paused() { None } else { Some(until) };
                    tick(a);
                }
                CMD_SYNC => {
                    let _ = a.wake.send(());
                }
                CMD_SWITCH => {
                    let mut s = Settings::load();
                    s.notifications = !s.notifications;
                    s.save();
                    // keeps running (silently) only for the widget, or if scheduled tasks still need adding
                    set_autostart(wanted(&s));
                    a.paused_until = None;
                    tick(a);
                }
                CMD_WIDGET => {
                    widget::Saved::switch(!widget::Saved::load().on);
                    let _ = a.wake.send(()); // (for today's tasks)
                    tick(a);
                }
                CMD_QUIT => unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                },
                _ => {}
            },
            m if m == a.taskbar_created && m != 0 => {
                unsafe { add_tray(hwnd, a.icon) };
                a.tip.clear();
            }
            _ => return None,
        }
        Some(0)
    });
    if let Some(paused) = menu {
        show_menu(hwnd, paused);
    }
    if let Some(r) = handled {
        return r;
    }
    unsafe {
        match msg {
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub fn run_agent() {
    if agent_running() {
        return;
    }
    let settings = Settings::load();
    if !wanted(&settings) {
        return;
    }
    let Some(client) = config::load_client() else { return };
    // (None, but something is known: the sign-in has expired. Then it says so.)
    let known = Found::path().exists().then(String::new);
    let Some(mut refresh) = auth::stored_refresh_token().or(known) else { return };
    crate::toast::register();
    crate::popup::dpi_aware();
    crate::popup::load_snoozed();
    let shared = Arc::new(Shared::default());
    shared.found.lock().unwrap().items = Found::load().items; // (until Google has answered)
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let mut api = Api::new(client.clone(), refresh.clone(), None);
            let mut looks = Looks::default();
            let mut wait = HashMap::new();
            loop {
                // pick up a new sign-in (e.g. after Reconnect in the app)
                if let Some(r) = auth::stored_refresh_token().filter(|r| *r != refresh) {
                    refresh = r;
                    api = Api::new(client.clone(), refresh.clone(), None);
                    *shared.error.lock().unwrap() = None;
                }
                let (s, shown) = (Settings::load(), widget::Saved::load().on);
                if refresh.is_empty() {
                    send_ticks(&shared, |_, _, _| Err(auth::REAUTH.into()));
                    *shared.error.lock().unwrap() = Some(auth::REAUTH.into());
                } else {
                    send_ticks(&shared, |list, id, body| api.patch_task(list, id, body).map(|_| ()));
                    if !s.notifications && !shown {
                        *shared.found.lock().unwrap() = Found::default();
                        looks.soon();
                    } else if looks.due() {
                        let waiting = shown.then(tasks::load_schedule);
                        looks.look(&api, &s, &tasks::load_task_meta(), waiting.as_deref(), &shared, Local::now());
                        tell_agent();
                    }
                    run_schedule(&api, &shared, &mut wait);
                }
                match wake_rx.recv_timeout(until_next(&tasks::load_schedule(), Local::now())) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(()) => {
                        looks.soon();
                        while wake_rx.try_recv().is_ok() {}
                    }
                    _ => {}
                }
            }
        });
    }

    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let title = wide("Calendar notifications");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let icon = make_icon(0);
        add_tray(hwnd, icon);
        let tc = wide("TaskbarCreated");
        AGENT.with(|cell| {
            *cell.borrow_mut() = Some(Agent {
                hwnd,
                icon,
                big: make_icon(64),
                shared,
                wake: wake_tx,
                watch: Watch::load(),
                queue: VecDeque::new(),
                left: left(Local::now()),
                started: Instant::now(),
                paused_until: None,
                tip: String::new(),
                reauth_shown: false,
                taskbar_created: RegisterWindowMessageW(tc.as_ptr()),
            })
        });
        SetTimer(hwnd, 1, 10_000, None);
        PostMessageW(hwnd, WM_TIMER, 1, 0);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let nid = tray_data(hwnd, icon);
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Single-instance guard for the main window. Returns false if another window is already
/// open (and brings that one to the front).
pub fn claim_main_instance() -> bool {
    unsafe {
        let (name, class, title) = (wide("gcal-rs-main-window"), wide("Window Class"), wide("Calendar"));
        for _ in 0..50 {
            let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if GetLastError() != windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS {
                return true; // (never closed: it's there as long as the process)
            }
            windows_sys::Win32::Foundation::CloseHandle(mutex);
            // Another copy is running. It may still be starting up and not have its window yet, or
            // just be ending, so this goes on until there is a window that stays.
            let h = FindWindowW(class.as_ptr(), title.as_ptr());
            if !h.is_null() {
                if IsWindowVisible(h) == 0 {
                    // It was closed, but is still saving something. (Not SW_SHOW: the first one of
                    // a process counts as "the way it was started", which would un-maximize it.)
                    ShowWindow(h, SW_SHOWNA);
                }
                if IsIconic(h) != 0 {
                    ShowWindow(h, SW_RESTORE); // only when minimized: it would un-maximize too
                }
                SetForegroundWindow(h);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !h.is_null() && IsWindow(h) != 0 {
                return false;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Reminder, local_at};
    use chrono::NaiveDate;

    fn at(h: i64, m: i64) -> DateTime<Local> {
        local_at(NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(), h * 60 + m)
    }
    fn popup(minutes: i64) -> Reminder {
        Reminder { method: "popup".into(), minutes }
    }
    /// A calendar that reminds 10 minutes before, and an event in it from 10:00 to 11:00.
    fn sample() -> (Calendar, Event) {
        let c = Calendar { id: "c".into(), default_reminders: vec![popup(10), Reminder { method: "email".into(), minutes: 30 }], ..Default::default() };
        (c, Event { id: "e".into(), cal_id: "c".into(), title: "Study".into(), start: at(10, 0), end: at(11, 0), use_default_reminders: true, ..Default::default() })
    }
    fn text(d: &Due, now: DateTime<Local>) -> String {
        d.what.lines(now).join("\n")
    }
    /// When its notifications come and what they say then.
    fn shown(ev: &Event, c: &Calendar, s: &Settings) -> Vec<String> {
        let mut v = dues_of(ev, c, s);
        in_order(&mut v);
        v.iter().map(|d| format!("{} {}", d.at.format("%H:%M"), text(d, d.at))).collect()
    }

    const TEN: &str = "09:50 In 10 min · 10:00 – 11:00";
    const START: &str = "10:00 Now · 10:00 – 11:00";
    const END: &str = "11:00 Time's up · 10:00 – 11:00";

    #[test]
    fn any_mix_of_notifications() {
        let (c, mut ev) = sample();
        let mut s = Settings::default();
        assert_eq!(shown(&ev, &c, &s), [TEN]);
        ev.notify_end = true;
        assert_eq!(shown(&ev, &c, &s), [TEN, END]);
        (ev.use_default_reminders, ev.reminders) = (false, vec![popup(0)]);
        assert_eq!(shown(&ev, &c, &s), [START, END]);
        ev.reminders = vec![];
        assert_eq!(shown(&ev, &c, &s), [END]);
        // for every event: besides its own ones, but not twice
        ev.notify_end = false;
        (s.notify_every_start, s.notify_every_end) = (true, true);
        assert_eq!(shown(&ev, &c, &s), [START, END]);
        (ev.reminders, ev.notify_end) = (vec![popup(0), popup(10)], true);
        assert_eq!(shown(&ev, &c, &s), [TEN, START, END]);
        s.notify_every_end = false;
        ev.notify_end = false;
        assert_eq!(shown(&ev, &c, &s), [TEN, START]);
        // each is remembered on its own (the one at the start the way older versions did)
        ev.notify_end = true;
        let keys: Vec<String> = dues_of(&ev, &c, &s).into_iter().map(|d| d.key).collect();
        let (a, b) = (at(10, 0).timestamp(), at(11, 0).timestamp());
        assert_eq!(keys, [format!("c|e|{a}|0"), format!("c|e|{a}|10"), format!("c|e|{b}|end")]);
    }

    /// The PC is turned off while reminders are on the screen.
    #[test]
    fn left_on_the_screen() {
        let (c, ev) = sample();
        let v: Vec<Content> = dues_of(&Event { notify_end: true, ..ev }, &c, &Settings::default()).into_iter().map(|d| d.what).collect();
        let (ten, end) = (&v[0], &v[1]);
        let back = |v: &[&Content], off, on| {
            leave(v.iter().map(|c| (*c).clone()).collect(), off);
            let v: Vec<String> = left(on).iter().map(|c| c.lines(on).join("|")).collect();
            assert!(!left_path().exists() && left(on).is_empty());
            v.join(", ")
        };
        // right away, and after a while: the event isn't over yet
        assert_eq!(back(&[ten, &info("Calendar", "Something else")], at(9, 55), at(9, 56)), "In 4 min · 10:00 – 11:00");
        assert_eq!(back(&[ten], at(9, 55), at(10, 40)), "Now · 10:00 – 11:00");
        assert_eq!(back(&[ten], at(9, 55), at(11, 1)), "");
        // what's over still comes back if that took no longer than an update of Windows
        assert_eq!(back(&[ten, end], at(11, 2), at(11, 10)), "Ended · 10:00 – 11:00, Time's up · 10:00 – 11:00");
        assert_eq!(back(&[ten, end], at(11, 2), at(11, 20)), "");
        // nothing was there, or someone signed out
        assert_eq!(back(&[], at(9, 55), at(9, 56)), "");
        leave(vec![ten.clone()], at(9, 55));
        assert!(left_path().exists());
        forget();
        assert!(left(at(9, 56)).is_empty());
    }

    #[test]
    fn some_events_have_no_end_to_notify_about() {
        let (c, ev) = sample();
        let s = Settings { notify_every_start: true, notify_every_end: true, ..Default::default() };
        let none = |ev: Event| shown(&ev, &c, &s);
        assert!(none(Event { all_day: true, notify_end: true, ..ev.clone() }).is_empty());
        assert_eq!(none(Event { end: ev.start, notify_end: true, ..ev.clone() }).len(), 2, "it's over when it starts");
        assert_eq!(none(Event { event_type: "workingLocation".into(), ..ev.clone() }), [TEN]);
        let me = crate::model::Attendee { is_self: true, status: "declined".into(), ..Default::default() };
        assert!(none(Event { attendees: vec![me], notify_end: true, ..ev.clone() }).is_empty());
    }

    #[test]
    fn the_text_is_right_when_its_shown() {
        let (c, ev) = sample();
        let d = &dues_of(&ev, &c, &Settings::default())[0];
        let begin = |now| text(d, now).split(" · ").next().unwrap().to_string();
        let s = Duration::seconds;
        assert_eq!([at(9, 50) + s(9), at(9, 57), at(9, 59) - s(5), at(10, 0) - s(20)].map(begin), ["In 10 min", "In 3 min", "In 1 min", "Now"]);
        assert_eq!([at(10, 0) + s(9), at(10, 59), at(11, 0), at(8, 0), at(-14, 0)].map(begin), ["Now", "Now", "Ended", "Today", "Tomorrow"]);
        assert_eq!([at(-24 * 3, 0), at(-24 * 8, 0)].map(begin), ["Tuesday", "Tue, Dec 8"]);
        // the place is on the second line
        let ev = Event { location: "Library".into(), notify_end: true, ..ev };
        let v: Vec<String> = dues_of(&ev, &c, &Settings::default()).iter().map(|d| text(d, d.at)).collect();
        assert_eq!(v, ["In 10 min · 10:00 – 11:00\nLibrary", "Time's up · 10:00 – 11:00\nLibrary"]);
        // all-day events
        let ev = Event { all_day: true, use_default_reminders: false, reminders: vec![popup(0), popup(600)], start: at(0, 0), end: at(24, 0), ..ev };
        let v: Vec<String> = dues_of(&ev, &c, &Settings::default()).iter().map(|d| text(d, d.at)).collect();
        assert_eq!(v, ["Today\nLibrary", "Tomorrow\nLibrary"]);
        let d = &dues_of(&ev, &c, &Settings::default())[0];
        assert_eq!([at(15, 0), at(-24 * 3, 0), at(30, 0)].map(|now| d.what.lines(now)[0].clone()), ["Today", "Tuesday, December 8", "Yesterday"]);
        // tasks
        let d = task_due("l", "Buy milk", at(0, 0).date_naive(), 18 * 60, true);
        assert_eq!([at(18, 0), at(23, 0), at(25, 0), at(-2, 0)].map(|now| text(&d, now)), ["Task · 18:00", "Task · 18:00", "Task · Yesterday · 18:00", "Task · Tomorrow · 18:00"]);
    }

    #[test]
    fn a_snoozed_one_may_not_be_right_any_more() {
        let (c, ev) = sample();
        let s = Settings::default();
        let found = |evs: &[&Event]| Found { dues: evs.iter().flat_map(|e| dues_of(e, &c, &s)).collect(), read: Some(at(9, 54)), ..Default::default() };
        let what = dues_of(&ev, &c, &s)[0].what.clone();
        let now = at(9, 55);
        assert!(found(&[&ev]).still(&what, &[], now));
        // it was moved, deleted, or it's in a calendar that's hidden now
        let moved = Event { start: at(12, 0), end: at(13, 0), ..ev.clone() };
        assert!(!found(&[&moved]).still(&what, &[], now) && !found(&[]).still(&what, &[], now));
        // (or not everything could be read)
        assert!(Found { read: None, ..found(&[]) }.still(&what, &[], now));
        // it's over: then it isn't found any more either, and this one was asked for
        assert!(found(&[]).still(&what, &[], at(12, 5)));
        // all day
        let day = Event { all_day: true, use_default_reminders: false, reminders: vec![popup(600)], start: at(24, 0), end: at(48, 0), ..ev.clone() };
        let what = dues_of(&day, &c, &s)[0].what.clone();
        assert!(found(&[&day]).still(&what, &[], at(15, 0)) && !found(&[&ev]).still(&what, &[], at(15, 0)));
        // tasks: one that's done isn't there any more
        let task = |list: &str| task_due(list, "Buy milk", at(0, 0).date_naive(), 9 * 60, true);
        let with = |v: Vec<Due>| Found { dues: v, read: Some(now), ..Default::default() };
        assert!(with(vec![task("l1")]).still(&task("l1").what, &[], now) && !with(vec![]).still(&task("l1").what, &[], now));
        // it got to Google since then, where its list is called differently, or couldn't yet
        assert!(with(vec![task("l1")]).still(&task("@default").what, &[], now));
        let waits = tasks::SchedTask { title: "Buy milk ".into(), ..Default::default() };
        assert!(with(vec![]).still(&task("l1").what, &[waits], now));
        // (yesterday's aren't looked for)
        assert!(with(vec![]).still(&task("l1").what, &[], at(24, 3)));
    }

    /// What `w` shows when it looks at `now`; `read`: when the last look at Google began.
    fn look(w: &mut Watch, dues: &[Due], read: Option<DateTime<Local>>, now: DateTime<Local>) -> Vec<String> {
        w.look(now);
        w.due(&Found { dues: dues.to_vec(), read, ..Default::default() }, now).iter().map(|d| format!("{} {}", d.at.format("%H:%M"), d.what.title)).collect()
    }
    /// Looks every half a minute, with Google just read. When something came, and what.
    fn runs(w: &mut Watch, dues: &[Due], from: DateTime<Local>, to: DateTime<Local>) -> Vec<String> {
        let mut out = vec![];
        for i in 0..=(to - from).num_seconds() / 30 {
            let now = from + Duration::seconds(i * 30);
            out.extend(look(w, dues, Some(now), now));
        }
        out
    }
    fn at_times(times: &[(i64, i64, &str)]) -> Vec<Due> {
        let (c, ev) = sample();
        times.iter().flat_map(|(h, m, t)| dues_of(&Event { id: t.to_string(), title: t.to_string(), start: at(*h, *m), end: at(*h + 1, *m), ..ev.clone() }, &c, &Settings::default())).collect()
    }

    #[test]
    fn each_comes_once() {
        let v = at_times(&[(10, 0, "Study"), (11, 0, "Read")]);
        let mut w = Watch::default();
        assert_eq!(runs(&mut w, &v, at(8, 0), at(10, 0)), ["09:50 Study"]);
        // it's remembered when the helper starts again
        w.save(at(10, 0));
        let mut w = Watch::load();
        assert_eq!(w.last, Some(at(10, 0)));
        assert_eq!(runs(&mut w, &v, at(10, 1), at(12, 0)), ["10:50 Read"]);
        // an event that's added a bit late still says so, but not hours later
        let mut w = Watch::default();
        assert!(runs(&mut w, &[], at(8, 0), at(9, 55)).is_empty());
        assert_eq!(runs(&mut w, &v[..1], at(9, 55), at(10, 20)), ["09:50 Study"]);
        let mut w = Watch::default();
        assert!(runs(&mut w, &[], at(8, 0), at(10, 20)).is_empty());
        assert!(runs(&mut w, &v[..1], at(10, 20), at(10, 40)).is_empty(), "it was made after its reminder's time");
    }

    #[test]
    fn what_came_while_the_pc_was_off() {
        // a day before, two events in the morning, one now, one later
        let (c, ev) = sample();
        let day_before = Event { id: "trip".into(), title: "Trip".into(), all_day: true, use_default_reminders: false, reminders: vec![popup(900)], start: at(24, 0), end: at(48, 0), ..ev };
        let mut v = at_times(&[(8, 0, "Gym"), (9, 0, "Early"), (12, 0, "Now"), (13, 30, "Later")]);
        v.extend(dues_of(&day_before, &c, &Settings::default())); // (at 9:00)
        in_order(&mut v);
        let on = |w: &mut Watch, from, to| runs(w, &v, from, to);
        let mut w = Watch::default();
        assert_eq!(on(&mut w, at(7, 0), at(8, 0)), ["07:50 Gym"]);
        // off from 8:00 to 12:20: the event that's on, and the one that's still to come
        assert_eq!(on(&mut w, at(12, 20), at(13, 0)), ["09:00 Trip", "11:50 Now"]);
        assert_eq!(on(&mut w, at(13, 0), at(14, 0)), ["13:20 Later"]);

        // they wait for a new look at Google: this one was moved meanwhile
        let mut w = Watch::default();
        assert!(look(&mut w, &v, Some(at(8, 10)), at(8, 10)).is_empty() && w.missed.is_empty());
        assert!(look(&mut w, &v, Some(at(8, 10)), at(12, 20)).is_empty());
        let moved: Vec<Due> = v.iter().filter(|d| d.what.title != "Now").cloned().collect();
        assert_eq!(look(&mut w, &moved, Some(at(12, 20)), at(12, 20) + Duration::seconds(10)), ["09:00 Trip"]);
        assert!(w.missed.is_empty());
        // ...but not forever, if there's no internet
        let mut w = Watch { last: Some(at(8, 0)), ..Default::default() };
        assert!(look(&mut w, &v, Some(at(8, 0)), at(12, 20)).is_empty());
        w.last = Some(at(12, 22));
        assert_eq!(look(&mut w, &v, Some(at(8, 0)), at(12, 23)), ["09:00 Trip", "11:50 Now"]);
        // what's added later wasn't missed
        let mut w = Watch { last: Some(at(8, 0)), ..Default::default() };
        assert!(runs(&mut w, &[], at(12, 20), at(12, 30)).is_empty());
        assert!(on(&mut w, at(12, 30), at(12, 40)).is_empty());
    }

    #[test]
    fn whats_still_worth_knowing() {
        let (c, mut ev) = sample();
        ev.notify_end = true;
        let v = dues_of(&ev, &c, &Settings::default());
        let m = |d: &Due, h, min| d.matters(at(h, min));
        assert!(m(&v[0], 9, 55) && m(&v[0], 10, 59) && !m(&v[0], 11, 0), "until it's over");
        assert!(m(&v[1], 11, 10) && !m(&v[1], 11, 20));
        ev.end = at(10, 5);
        assert!(m(&dues_of(&ev, &c, &Settings::default())[0], 10, 25), "a short one is still news");
        let d = task_due("l", "t", at(0, 0).date_naive(), 18 * 60, true);
        assert!(m(&d, 23, 0) && !m(&d, 25, 0));
    }

    /// Google, as far as reminders are concerned.
    #[derive(Default)]
    struct Pretend {
        events: Vec<Event>,
        tasks: Vec<GTask>,
        /// These can't be read, and why.
        broken: HashMap<String, String>,
    }
    impl Pretend {
        fn check(&self, what: &str) -> Result<(), String> {
            self.broken.get(what).map_or(Ok(()), |e| Err(e.clone()))
        }
    }
    impl Source for Pretend {
        fn calendars(&self) -> Result<Vec<Calendar>, String> {
            self.check("calendars")?;
            Ok(["a", "b", "hidden"].map(|id| Calendar { id: id.into(), selected: id != "hidden", default_reminders: vec![popup(10)], ..Default::default() }).into())
        }
        fn events(&self, cal: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
            assert_ne!(cal, "hidden");
            self.check(cal)?;
            Ok(self.events.iter().filter(|e| e.cal_id == cal && e.end > min && e.start < max).cloned().collect())
        }
        fn task_lists(&self) -> Result<Vec<TaskList>, String> {
            self.check("lists")?;
            Ok(["l", "m"].map(|id| TaskList { id: id.into(), title: id.into() }).into())
        }
        fn tasks(&self, list: &str) -> Result<Vec<GTask>, String> {
            self.check(list)?;
            Ok(self.tasks.iter().filter(|t| t.list == list).cloned().collect())
        }
    }
    fn titles(f: &Found) -> Vec<&str> {
        f.dues.iter().map(|d| d.what.title.as_str()).collect()
    }

    #[test]
    fn what_cant_be_read_stays() {
        let (_, ev) = sample();
        let ev = |cal: &str, h: i64| Event { id: format!("{cal}{h}"), cal_id: cal.into(), title: format!("{cal} {h}"), start: at(h, 0), end: at(h + 1, 0), ..ev.clone() };
        let task = |list: &str| GTask { id: list.into(), list: list.into(), title: format!("task {list}"), due: Some(at(0, 0).date_naive()), ..Default::default() };
        let metas: Metas = ["l", "m"].map(|l| (tasks::series_key(l, &format!("task {l}")), tasks::TaskMeta { minute: Some(18 * 60), ..Default::default() })).into();
        let mut g = Pretend { events: vec![ev("a", 10), ev("b", 12), ev("hidden", 11)], tasks: vec![task("l"), task("m")], ..Default::default() };
        let s = Settings::default();
        let now = at(8, 0);
        let first = collect(&g, &s, &Found::default(), &metas, None, now, true).unwrap();
        assert_eq!(titles(&first), ["a 10", "b 12", "task l", "task m"]);
        assert_eq!(first.read, Some(now));
        // "b" and one of the task lists don't answer; "a" has changed
        let busy = "Google error 503: backend".to_string();
        g.broken = ["b", "m"].map(|k| (k.to_string(), busy.clone())).into();
        g.events[0] = ev("a", 11);
        g.tasks.remove(0);
        let f = collect(&g, &s, &first, &metas, None, now, false).unwrap();
        assert_eq!(titles(&f), ["a 11", "b 12", "task m"]);
        assert_eq!(f.read, None, "not all of it is new");
        // no task lists at all, and then one that's gone for good
        g.broken = [("lists".to_string(), busy)].into();
        assert_eq!(titles(&collect(&g, &s, &first, &metas, None, now, false).unwrap()), ["a 11", "b 12", "task l", "task m"]);
        g.broken = [("b".to_string(), "Google error 404: Not Found".to_string())].into();
        assert!(collect(&g, &s, &first, &metas, None, now, false).unwrap().read.is_some());
        g.broken = [("calendars".to_string(), auth::REAUTH.to_string())].into();
        assert_eq!(collect(&g, &s, &first, &metas, None, now, false).err().as_deref(), Some(auth::REAUTH));
    }

    /// What the today widget shows.
    #[test]
    fn whats_on_today() {
        let (_, ev) = sample();
        let ev = |cal: &str, h: i64, len: i64| Event { id: format!("{cal}{h}"), cal_id: cal.into(), title: format!("{cal} {h}"), start: at(h, 0), end: at(h + len, 0), ..ev.clone() };
        let task = |list: &str, title: &str, day: i64, done: bool| GTask { id: format!("{title}{day}"), list: list.into(), title: title.into(), due: Some(at(24 * day, 0).date_naive()), done, ..Default::default() };
        let me = crate::model::Attendee { is_self: true, status: "declined".into(), ..Default::default() };
        let mut g = Pretend {
            events: vec![
                ev("a", 1, 1), // (hours ago)
                ev("a", -5, 7),
                ev("a", 33, 1),
                Event { all_day: true, ..ev("b", 0, 24) },
                Event { attendees: vec![me], ..ev("b", 14, 1) },
                Event { event_type: "workingLocation".into(), all_day: true, ..ev("b", 0, 24) },
                ev("hidden", 11, 1),
                ev("a", 24 * 5, 1),
            ],
            tasks: vec![task("l", "Milk", 0, false), task("l", "Done", 0, true), task("m", "Done tomorrow", 1, true), task("m", "Rent", 1, false), task("m", "Old", -1, false), task("m", "Later", 3, false)],
            ..Default::default()
        };
        let waits = |title: &str, day: i64| SchedTask { id: title.into(), title: title.into(), date: at(24 * day, 0).date_naive(), minute: Some(20 * 60), ..Default::default() };
        let waiting = [waits("Call Mom", 0), waits("Next week", 7)];
        // (one that repeats: Google only tells about the next one when this one is done)
        let metas: Metas = [(tasks::series_key("l", "Milk"), tasks::TaskMeta { minute: Some(9 * 60), rrule: Some("RRULE:FREQ=DAILY".into()), start: Some(at(0, 0).date_naive()), ..Default::default() })].into();
        let s = Settings { tasks_color: Some([1, 2, 3]), ..Default::default() };
        let now = at(8, 0);
        let day = |f: &Found, d: i64| {
            let mut v: Vec<(DateTime<Local>, String)> = f.items.iter().filter(|i| i.on(at(24 * d, 0).date_naive())).map(|i| (i.start, format!("{}|{}", i.cal, i.id))).collect();
            v.sort();
            v.into_iter().map(|x| x.1).collect::<Vec<_>>()
        };
        for far in [false, true] {
            let f = collect(&g, &s, &Found::default(), &metas, Some(&waiting), now, far).unwrap();
            assert_eq!(day(&f, 0), ["a|a-5", "__tasks|t|l|Done0", "b|b0", "a|a1", "__tasks|t|l|Milk0", "__tasks|s|Call Mom|2026-12-08"]);
            assert_eq!(day(&f, 1), ["__tasks|t|m|Rent1", "__tasks|r|l|2026-12-09|Milk", "a|a33"]);
            assert_eq!(f.items.len(), 9);
            assert_eq!(f.items.iter().filter(|i| i.done).map(|i| i.id.as_str()).collect::<Vec<_>>(), ["t|l|Done0"]);
        }
        let first = collect(&g, &s, &Found::default(), &metas, Some(&waiting), now, true).unwrap();
        // without the widget only the events (and the reminders of timed tasks), with hidden tasks as well
        assert_eq!(day(&collect(&g, &s, &first, &metas, None, now, false).unwrap(), 0), ["a|a-5", "b|b0", "a|a1"]);
        let hidden = Settings { cal_visible: [(TASKS_CAL.to_string(), false)].into(), ..s.clone() };
        let f = collect(&g, &hidden, &first, &metas, Some(&waiting), now, false).unwrap();
        assert_eq!((day(&f, 0), titles(&f).contains(&"Milk")), (vec!["a|a-5".to_string(), "b|b0".into(), "a|a1".into()], true));
        // what can't be read right now stays; what waits here is always known
        let busy = "Google error 503: backend".to_string();
        g.broken = ["a", "l"].map(|k| (k.to_string(), busy.clone())).into();
        g.events.clear();
        g.tasks.clear();
        let f = collect(&g, &s, &first, &metas, Some(&waiting[1..]), now, false).unwrap();
        assert_eq!((day(&f, 0), f.read), (vec!["a|a-5".to_string(), "__tasks|t|l|Done0".into(), "a|a1".into(), "__tasks|t|l|Milk0".into()], None));
        g.broken = [("lists".to_string(), busy)].into();
        let f = collect(&g, &s, &first, &metas, Some(&waiting), now, false).unwrap();
        assert_eq!(day(&f, 0), ["__tasks|t|l|Done0", "__tasks|t|l|Milk0", "__tasks|s|Call Mom|2026-12-08"]);
        assert_eq!(day(&f, 1), ["__tasks|t|m|Rent1", "__tasks|r|l|2026-12-09|Milk"]);
        // no permission for tasks: there are none
        g.broken = [("lists".to_string(), NEED_SCOPE.to_string())].into();
        assert_eq!(day(&collect(&g, &s, &first, &metas, Some(&[]), now, false).unwrap(), 0), [""; 0]);
        // it's kept for the next start
        let mut kept = String::new();
        first.save(&mut kept);
        assert_eq!(Found::load().items, first.items);
        // (a file from before there was a widget)
        std::fs::write(Found::path(), r#"{"dues":[],"soon":[]}"#).unwrap();
        assert!(Found::load().items.is_empty());
    }

    /// Clicks on the circles of tasks in the widget.
    #[test]
    fn ticked_off_in_the_widget() {
        let item = |title: &str| {
            let ev = Event { id: format!("t|l|{title}"), cal_id: TASKS_CAL.into(), title: title.into(), start: at(0, 0), end: at(24, 0), all_day: true, event_type: "task".into(), ..Default::default() };
            widget::Item::new(&ev, TASK_COLOR)
        };
        let (sh, asked) = (Shared::default(), RefCell::new(vec![]));
        let begin = || sh.found.lock().unwrap().items = vec![item("Milk"), item("Rent")];
        let done = || sh.found.lock().unwrap().items.iter().map(|i| i.done).collect::<Vec<_>>();
        let trouble = || sh.trouble.lock().unwrap().map(|t| t.0);
        let google = |says: Result<(), &str>| {
            let says = says.map_err(String::from);
            send_ticks(&sh, |list, id, body| {
                asked.borrow_mut().push(format!("{list}/{id} {body}"));
                says.clone()
            });
            asked.take()
        };
        begin();
        assert_eq!(google(Ok(())), [""; 0]);
        sh.tick("t|l|Milk", true);
        assert_eq!(done(), [true, false], "it shows at once");
        // what Google said just before that comes in only now
        begin();
        sh.show_ticks();
        assert_eq!(done(), [true, false]);
        assert_eq!(google(Ok(())), [r#"l/Milk {"status":"completed"}"#]);
        assert_eq!((done(), google(Ok(()))), (vec![true, false], vec![]));
        // not done after all
        sh.tick("t|l|Milk", false);
        assert_eq!(google(Ok(())), [r#"l/Milk {"completed":null,"status":"needsAction"}"#]);
        // twice before anything was sent, and two different ones
        sh.tick("t|l|Milk", true);
        sh.tick("t|l|Milk", false);
        sh.tick("t|l|Milk", true);
        sh.tick("t|l|Rent", true);
        sh.tick("t|l|Rent", false);
        assert_eq!((google(Ok(())), done()), (vec![r#"l/Milk {"status":"completed"}"#.to_string()], vec![true, false]));
        // it doesn't work: then it isn't done, and it says why until the next click
        for (says, why) in [(format!("{NO_CONNECTION}: dns"), Some("No connection, so that isn't saved")), ("Google Tasks error 404: Not Found".into(), Some("Google didn't save that. Try again")), (auth::REAUTH.into(), None)] {
            begin();
            sh.tick("t|l|Rent", true);
            assert_eq!((done(), trouble()), (vec![false, true], None));
            assert_eq!((google(Err(&says)).len(), done(), trouble()), (1, vec![false, false], why));
        }
        // clicked again just while it's being sent
        for works in [true, false] {
            begin();
            sh.tick("t|l|Rent", true);
            let sent = RefCell::new(vec![]);
            send_ticks(&sh, |_, _, body| {
                if sent.borrow().is_empty() {
                    sh.tick("t|l|Rent", false);
                }
                sent.borrow_mut().push(body["status"].as_str().unwrap().to_string());
                if works { Ok(()) } else { Err("Google Tasks error 500: Backend Error".into()) }
            });
            let expected = if works { vec!["completed", "needsAction"] } else { vec!["completed"] };
            assert_eq!((sent.take(), done()), (expected.into_iter().map(String::from).collect(), vec![false, false]), "{works}");
            assert!(sh.ticks.lock().unwrap().is_empty());
        }
    }

    /// The same with requests that a Google would understand.
    #[test]
    fn ticked_off_at_google() {
        let (now, a) = (Local::now(), crate::nettest::Account::new(vec![]));
        for (list, title) in [("l1", "Buy milk"), ("l2", "Bread")] {
            a.add_task(list, title, Some(now.date_naive()));
        }
        let (api, sh, metas) = (a.api(), Shared::default(), Metas::new());
        let look = || {
            *sh.found.lock().unwrap() = collect(&api, &Settings::default(), &Found::default(), &metas, Some(&[]), now, false).unwrap();
            let mut v: Vec<(String, bool)> = sh.found.lock().unwrap().items.iter().map(|i| (i.id.clone(), i.done)).collect();
            v.sort();
            v
        };
        let first = look();
        assert_eq!(first.iter().map(|x| x.1).collect::<Vec<_>>(), [false, false]);
        for done in [true, false, true] {
            sh.tick(&first[1].0, done);
            send_ticks(&sh, |list, id, body| api.patch_task(list, id, body).map(|_| ()));
            assert_eq!((look()[1].clone(), look()[0].1), ((first[1].0.clone(), done), false));
            assert!(sh.trouble.lock().unwrap().is_none());
        }
        // it was deleted meanwhile
        a.tasks.lock().unwrap().clear();
        sh.tick(&first[0].0, true);
        send_ticks(&sh, |list, id, body| api.patch_task(list, id, body).map(|_| ()));
        assert!(sh.trouble.lock().unwrap().is_some() && look().is_empty());
    }

    /// Birthdays are in the main calendar at Google, but a calendar of their own here. They come a
    /// week before and on the day.
    #[test]
    fn of_birthdays() {
        use crate::birthdays::BIRTHDAYS_CAL;
        use crate::edittest::{ME, a_birthday};
        let born = |d| NaiveDate::from_ymd_opt(1990, 12, d).unwrap();
        let a = crate::nettest::Account::new(vec![(ME, a_birthday("dana0", "Dana", born(8), Some("people/c1"))), (ME, a_birthday("mom00", "Mom", born(15), None))]);
        let (api, now) = (a.api(), at(8, 0));
        let look = |hidden: &[&str], old: &Found, now, far| {
            let s = Settings { cal_visible: hidden.iter().map(|c| (c.to_string(), false)).collect(), ..Default::default() };
            collect(&api, &s, old, &Metas::new(), Some(&[]), now, far).unwrap()
        };
        let find = |hidden: &[&str], old: &Found, far| look(hidden, old, now, far);
        let come = |f: &Found| {
            let mut v = f.dues.clone();
            in_order(&mut v);
            v.iter().map(|d| format!("{} {}: {}", d.at.format("%-d. %H:%M"), d.what.title, text(d, d.at))).collect::<Vec<_>>()
        };
        for hidden in [&[][..], &[ME]] {
            let far = find(hidden, &Found::default(), true);
            for f in [&far, &find(hidden, &far, false)] {
                assert_eq!(come(f), ["1. 09:00 Dana: Tuesday, December 8", "8. 09:00 Dana: Today", "8. 09:00 Mom: Tuesday, December 15"]);
                assert_eq!(runs(&mut Watch::default(), &f.dues, at(8, 0), at(10, 0)), ["09:00 Dana", "09:00 Mom"]);
                let shown: Vec<_> = f.items.iter().map(|i| (i.cal.as_str(), i.id.split('_').next().unwrap(), i.on(now.date_naive()))).collect();
                assert_eq!(shown, [(BIRTHDAYS_CAL, "dana0", true)]);
                assert_eq!(f.dues[0].what.wanted().unwrap().key.0, BIRTHDAYS_CAL);
            }
        }
        let f = find(&[BIRTHDAYS_CAL], &Found::default(), true);
        assert!(f.dues.is_empty() && f.items.is_empty());
        // a week later
        let f = look(&[], &Found::default(), at(24 * 6, 0), false);
        assert_eq!(come(&f), ["8. 09:00 Mom: Tuesday, December 15", "15. 09:00 Mom: Today"]);
    }

    #[test]
    fn a_reminder_opens_its_event() {
        let (c, ev) = sample();
        let ev = Event { notify_end: true, ..ev };
        let v = dues_of(&ev, &c, &Settings::default());
        let day = at(0, 0).date_naive();
        assert_eq!(v[0].what.wanted(), Some(Wanted { key: ("c".into(), "e".into()), day }));
        // (the one at the end comes on that day)
        crate::model::NOW.set(Some(at(11, 0).naive_local()));
        assert_eq!(v[1].what.wanted(), v[0].what.wanted());
        crate::model::NOW.set(None);
        assert_eq!(task_due("l", "Buy | milk", day, 60, true).what.wanted(), Some(Wanted::task("Buy | milk", day)));
        assert_eq!(info("Calendar", "Your sign-in expired").wanted(), None);
        // a click starts the calendar with it (once, even if Windows tells about it twice)
        crate::outside::noted();
        open_app(v[0].what.wanted().as_ref());
        open_app(None);
        assert_eq!(crate::outside::noted(), [r#"start ["gcalrs:show/2026-12-08/c/e"]"#]);
    }

    /// Without a connection it looks again soon, and still knows what was coming when the PC was
    /// turned off.
    #[test]
    fn started_without_a_connection() {
        let (_, ev) = sample();
        let event = |h: i64, title: &str| Event { id: title.into(), cal_id: "a".into(), title: title.into(), start: at(h, 0), end: at(h + 1, 0), ..ev.clone() };
        let task = GTask { id: "t".into(), list: "l".into(), title: "Buy milk".into(), due: Some(at(0, 0).date_naive()), ..Default::default() };
        let metas: Metas = [(tasks::series_key("l", "Buy milk"), tasks::TaskMeta { minute: Some(18 * 60), ..Default::default() })].into();
        let mut g = Pretend { events: vec![event(10, "Study"), event(33, "Gym")], tasks: vec![task], ..Default::default() };
        let s = Settings::default();
        let known = |sh: &Shared| titles(&sh.found.lock().unwrap()).join(", ");
        let offline = |g: &mut Pretend| g.broken = [("calendars".to_string(), format!("{NO_CONNECTION}: dns"))].into();

        // the first time there's nothing it could know
        let (mut looks, sh) = (Looks::default(), Shared::default());
        assert!(looks.due());
        offline(&mut g);
        looks.look(&g, &s, &metas, None, &sh, at(8, 0));
        assert_eq!((known(&sh).as_str(), looks.every, looks.due()), ("", 30, false));
        g.broken.clear();
        looks.look(&g, &s, &metas, None, &sh, at(8, 1));
        let all = "Study, Buy milk, Gym";
        assert_eq!((known(&sh).as_str(), looks.every), (all, LOOK));

        // the PC is off, and there's no connection when it's on again
        let (mut looks, sh) = (Looks::default(), Shared::default());
        offline(&mut g);
        looks.look(&g, &s, &metas, None, &sh, at(9, 45));
        assert_eq!((known(&sh).as_str(), looks.every), (all, 30));
        {
            let f = sh.found.lock().unwrap();
            assert_eq!((f.read, f.soon.len()), (None, 2));
            assert_eq!(tip(&f, None, at(9, 45), true), "Next: Study, 10:00");
            let mut w = Watch { last: Some(at(8, 1)), ..Default::default() };
            let mut out = vec![];
            for i in 0..=60 {
                let now = at(9, 45) + Duration::seconds(30 * i);
                w.look(now);
                out.extend(w.due(&f, now).iter().map(|d| format!("{} {}", now.format("%H:%M"), d.what.title)));
            }
            assert_eq!(out, ["09:50 Study"]);
        }
        // what it finds later counts
        g.broken.clear();
        g.events.remove(0);
        looks.look(&g, &s, &metas, None, &sh, at(9, 46));
        assert_eq!((known(&sh).as_str(), looks.every), ("Buy milk, Gym", LOOK));
        offline(&mut g);
        looks.look(&g, &s, &metas, None, &sh, at(9, 47));
        assert_eq!(known(&sh), "Buy milk, Gym");

        // Google is busy: longer and longer waits, until everything could be read
        looks.soon();
        let mut waits = vec![];
        for (what, n) in [("b", 3), ("calendars", 2)] {
            g.broken = [(what.to_string(), "Google error 503: backend".to_string())].into();
            for _ in 0..n {
                looks.look(&g, &s, &metas, None, &sh, at(9, 48));
                waits.push(looks.every);
            }
        }
        g.broken.clear();
        looks.look(&g, &s, &metas, None, &sh, at(9, 49));
        waits.push(looks.every);
        assert_eq!((waits, looks.failed), (vec![60, 120, 240, 240, 240, LOOK], 0));

        // someone signed out
        forget();
        let sh = Shared::default();
        offline(&mut g);
        Looks::default().look(&g, &s, &metas, None, &sh, at(10, 0));
        assert_eq!(known(&sh), "");
    }

    /// Reminders long before the event: those are further away than the two days it usually looks at.
    #[test]
    fn a_week_before() {
        let (_, ev) = sample();
        let start = at(24 * 7 + 10, 0);
        let ev = Event { cal_id: "a".into(), use_default_reminders: false, reminders: vec![popup(7 * 1440), popup(3 * 1440), popup(60)], start, end: start + Duration::hours(1), ..ev };
        let mut g = Pretend { events: vec![ev], ..Default::default() };
        let (s, none) = (Settings::default(), Metas::new());
        let mut known = Found::default();
        let mut out = vec![];
        let mut w = Watch::default();
        // it looks every four minutes, and far ahead every hour
        for i in 0..(24 * 15 * 8) {
            let now = at(0, 0) + Duration::seconds(i * 450);
            let f = collect(&g, &s, &known, &none, None, now, i % 8 == 0).unwrap();
            assert!(f.dues.iter().all(|d| d.at < now + NEAR || d.begins() < now + NEAR));
            w.last = None; // (awake all the time)
            out.extend(w.due(&f, now).iter().map(|d| (d.at - start).num_minutes()));
            known = f;
        }
        assert_eq!(out, [-7 * 1440, -3 * 1440, -60]);
        // it's deleted: gone at the next look far ahead
        let now = at(1, 0);
        let f = collect(&g, &s, &Found::default(), &none, None, now, true).unwrap();
        assert_eq!(f.dues.len(), 1, "the others come later");
        g.events.clear();
        assert_eq!(collect(&g, &s, &f, &none, None, now, false).unwrap().dues.len(), 1);
        assert!(collect(&g, &s, &f, &none, None, now, true).unwrap().dues.is_empty());
    }

    #[test]
    fn the_tray_icon_says_whats_next() {
        let f = Found { soon: vec![(at(10, 0), at(12, 0), "Study".into()), (at(11, 0), at(11, 30), "Call".into()), (at(33, 0), at(34, 0), "A title that's much longer than a tray icon has room for".into())], ..Default::default() };
        let tip = |now| tip(&f, None, now, true);
        assert_eq!(tip(at(9, 0)), "Next: Study, 10:00");
        assert_eq!(tip(at(10, 30)), "Now: Study, until 12:00\nNext: Call, 11:00");
        assert_eq!(tip(at(11, 10)), "Now: Call, until 11:30\nNext: A title that's much longer than a tray …, tomorrow 09:00");
        assert_eq!(tip(at(40, 0)), "Calendar");
        assert_eq!(super::tip(&f, Some(at(12, 0)), at(11, 0), true), "Calendar notifications are paused until 12:00");
        assert_eq!(super::tip(&f, Some(at(24, 0)), at(11, 0), true), "Calendar notifications are paused until tomorrow");
    }

    /// Google Tasks, with answers that get lost.
    #[derive(Default)]
    struct Tasks {
        there: RefCell<Vec<GTask>>,
        /// What happens to the next ones that are added.
        fate: RefCell<VecDeque<&'static str>>,
        asked: RefCell<usize>,
    }
    impl tasks::Google for Tasks {
        fn list(&self, list: &str) -> Result<Vec<GTask>, String> {
            Ok(self.there.borrow().iter().filter(|t| t.list == list).cloned().collect())
        }
        fn add(&self, t: &GTask) -> Result<GTask, String> {
            *self.asked.borrow_mut() += 1;
            if t.list == "gone" {
                return Err("Google Tasks error 404: Not Found".into());
            }
            let n = self.there.borrow().len();
            let new = GTask { id: format!("g{n}"), list: if t.list == "@default" { "main".into() } else { t.list.clone() }, ..t.clone() };
            match self.fate.borrow_mut().pop_front() {
                Some("lost") => {
                    self.there.borrow_mut().push(new);
                    Err(format!("{NO_CONNECTION}: timed out"))
                }
                Some("offline") => Err(format!("{NO_CONNECTION}: offline")),
                Some("refused") => Err("Google Tasks error 403: no".into()),
                _ => {
                    self.there.borrow_mut().push(new.clone());
                    Ok(new)
                }
            }
        }
        fn patch(&self, _: &str, _: &str, _: &serde_json::Value) -> Result<(), String> {
            unreachable!()
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }

    #[test]
    fn tasks_whose_time_has_come() {
        let ago = Local::now() - Duration::minutes(5);
        let task = |title: &str, list: &str| tasks::SchedTask { id: title.into(), title: title.into(), list: list.into(), date: ago.date_naive(), minute: Some(crate::model::minute_of_day(&ago)), ..Default::default() };
        let later = tasks::SchedTask { minute: None, ..task("e", "l") };
        tasks::update_schedule(|v| v.extend([task("a", "l"), task("b", "gone"), task("c", "l"), task("d", ""), later]));
        let (g, shared, mut wait) = (Tasks::default(), Shared::default(), HashMap::new());
        g.fate.borrow_mut().extend(["lost"]);
        let titles = || g.there.borrow().iter().map(|t| format!("{}/{}", t.list, t.title)).collect::<Vec<_>>();
        run_schedule(&g, &shared, &mut wait);
        assert_eq!(titles(), ["l/a"]);
        assert!(tasks::load_schedule()[0].tried);
        // (reminders don't wait for the connection)
        let said = || shared.created.lock().unwrap().iter().map(|d| format!("{} {}", d.what.title, d.what.reminder)).collect::<Vec<_>>();
        assert_eq!(said(), ["a true", "b true", "c true", "d true"]);
        // the next time it's found there; a deleted list doesn't matter; one that's turned down
        // doesn't keep the others from getting there
        g.fate.borrow_mut().extend(["ok", "refused"]);
        run_schedule(&g, &shared, &mut wait);
        assert_eq!(titles(), ["l/a", "main/b", "main/d", "l/e"]);
        assert_eq!(said(), ["a true", "b true", "c true", "d true", "e false"]);
        // (that one is tried again later)
        let n = *g.asked.borrow();
        run_schedule(&g, &shared, &mut wait);
        assert_eq!((*g.asked.borrow(), tasks::load_schedule().len()), (n, 1));
        wait.clear();
        run_schedule(&g, &shared, &mut wait);
        assert_eq!((titles().len(), said().len()), (5, 5));
        assert!(tasks::load_schedule().is_empty());
        // its reminder is the one a timed task has anyway, so it comes only once
        let there: Vec<GTask> = g.there.borrow().clone();
        let same = tasks::timed_occurrences(&tasks::load_task_meta(), &there, ago.date_naive(), ago.date_naive());
        let mut same: Vec<String> = same.iter().map(|(l, t, d, m)| task_due(l, t, *d, *m, true).key).collect();
        let mut told = shared.told.lock().unwrap().clone();
        same.sort();
        told.sort();
        assert_eq!((same.len(), same), (4, told));
    }

    #[test]
    fn it_wakes_up_for_the_next_task() {
        let now = at(10, 0);
        let task = |minute: u32, rrule: Option<&str>| tasks::SchedTask { id: "a".into(), date: at(0, 0).date_naive(), minute: Some(minute), rrule: rrule.map(String::from), ..Default::default() };
        let secs = |v: &[tasks::SchedTask], now| until_next(v, now).as_secs();
        assert_eq!(secs(&[], now), 30);
        assert_eq!(secs(&[task(601, None)], now), 30);
        assert_eq!(secs(&[task(700, None), task(601, None)], now + Duration::seconds(50)), 10);
        // (one that's due already doesn't keep it awake)
        assert_eq!(secs(&[task(600, None), task(599, None)], now), 30);
        // tomorrow's
        assert_eq!(secs(&[task(0, Some("RRULE:FREQ=DAILY"))], at(23, 59) + Duration::seconds(55)), 5);
    }

    /// All of it over HTTP, with a connection that keeps breaking off: no reminder gets lost, and
    /// every task gets there once.
    #[test]
    fn with_a_bad_connection() {
        use crate::edittest::{Dice, gone, repeating, seeds, single};
        use crate::nettest::Account;
        let me = "me@example.com";
        for seed in seeds(1, 6) {
            let now = Local::now();
            let d = |n| now.date_naive() + Duration::days(n);
            // (`me` has a default of 10 minutes, the others have none)
            let mut own = single("own00", "Dentist", d(1), 600, 60);
            own["reminders"] = serde_json::json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": 60 }] });
            own["extendedProperties"] = serde_json::json!({ "private": { "notifyAtEnd": "1" } });
            let mut far = single("far00", "Far away", d(20), 600, 60);
            far["reminders"] = serde_json::json!({ "useDefault": false, "overrides": [{ "method": "popup", "minutes": 19 * 1440 }] });
            let a = Account::new(vec![(me, single("gym00", "Gym", d(1), 420, 60)), ("work", own), ("family", single("fam00", "Dinner", d(1), 1140, 60)), (me, repeating("team0", "Team", d(-7), 900, 30, &["RRULE:FREQ=DAILY"])), (me, far)]);
            a.page.store(2, std::sync::atomic::Ordering::Relaxed);
            for list in ["l1", "l2"] {
                a.add_task(list, "Buy milk", Some(d(1)));
            }
            let metas: Metas = [(tasks::series_key("l2", "Buy milk"), tasks::TaskMeta { minute: Some(18 * 60), ..Default::default() })].into();
            let (api, s) = (a.api(), Settings::default());
            let what = |f: &Found| {
                let mut v: Vec<String> = f.dues.iter().map(|d| format!("{} {}", d.at.format("%d. %H:%M"), d.what.title)).collect();
                v.sort();
                v
            };
            let all = what(&collect(&api, &s, &Found::default(), &metas, None, now, true).unwrap());
            let day = d(1).format("%d.").to_string();
            for x in ["06:50 Gym", "09:00 Dentist", "10:00 Far away", "11:00 Dentist", "14:50 Team", "18:00 Buy milk"] {
                assert_eq!(all.iter().filter(|a| **a == format!("{day} {x}")).count(), 1, "{x} in {all:?}");
            }
            assert!(!all.iter().any(|x| x.contains("Dinner")), "{all:?}");
            // what can't be read now is still known from before
            *a.luck.lock().unwrap() = (Dice::new(seed), 15);
            let mut f = collect(&a.api(), &s, &Found::default(), &metas, None, now, true).unwrap_or_default();
            let (mut whole, mut n) = (f.read.is_some(), 0);
            while !whole || n < 5 {
                n += 1;
                assert!(n < 400, "seed {seed}: never read as a whole");
                let old = what(&f);
                match collect(&api, &s, &f, &metas, None, now, true) {
                    Ok(new) => f = new,
                    Err(e) => assert!(passes(&e), "{e}"),
                }
                assert!(old.iter().all(|x| what(&f).contains(x)), "seed {seed}: {old:?}, then {:?}", what(&f));
                whole |= f.read.is_some();
            }
            assert_eq!(what(&f), all, "seed {seed}");
            // tasks whose time has come
            a.luck.lock().unwrap().1 = 50;
            let _ = std::fs::remove_dir_all(crate::config::data_dir());
            let before = now - Duration::minutes(3);
            let due = |title: &str, list: &str| tasks::SchedTask { id: tasks::new_id(), title: title.into(), list: list.into(), date: before.date_naive(), minute: Some(crate::model::minute_of_day(&before)), ..Default::default() };
            let mut daily = due("Vitamins", "l1");
            (daily.rrule, daily.date) = (Some("RRULE:FREQ=DAILY".into()), before.date_naive() - Duration::days(2));
            tasks::update_schedule(|v| v.extend([due("Water the plants", "l2"), due("לקנות לחם", ""), due("Its list is gone", "nowhere"), daily]));
            let shared = Shared::default();
            let left = || tasks::load_schedule().iter().filter(|t| t.due_now(Local::now()).is_some()).count();
            let mut n = 0;
            while left() > 0 {
                n += 1;
                assert!(n < 400, "seed {seed}: {} tasks never get there", left());
                run_schedule(&api, &shared, &mut HashMap::new());
            }
            let mut there: Vec<String> = a.tasks.lock().unwrap().iter().filter(|(_, t)| t["title"] != "Buy milk" && !gone(t)).map(|(l, t)| format!("{l} {}", t["title"].as_str().unwrap())).collect();
            there.sort();
            assert_eq!(there, ["l1 Its list is gone", "l1 Vitamins", "l1 לקנות לחם", "l2 Water the plants"], "seed {seed}");
            assert_eq!((shared.created.lock().unwrap().len(), tasks::load_schedule().len()), (4, 1), "seed {seed}");
            assert!(shared.error.lock().unwrap().is_none());
        }
    }

    /// What's shown at `now`, one line for each time it looks.
    fn ticks(v: &[Due], now: DateTime<Local>) -> Vec<String> {
        let mut q: VecDeque<Due> = v.iter().filter(|d| d.at <= now).cloned().collect();
        let mut out = vec![];
        while !q.is_empty() {
            out.push(next(&mut q).iter().map(|d| format!("{} {}", d.what.title, text(d, now).split(" · ").next().unwrap())).collect::<Vec<_>>().join(", "));
        }
        out
    }

    #[test]
    fn one_ends_as_the_next_starts() {
        let (c, a) = sample();
        let s = Settings { notify_every_start: true, notify_every_end: true, ..Default::default() };
        let b = Event { id: "b".into(), title: "Read".into(), start: at(11, 0), end: at(12, 0), use_default_reminders: false, ..a.clone() };
        let mut v = dues_of(&b, &c, &s);
        v.extend(dues_of(&a, &c, &s));
        in_order(&mut v);
        let all: Vec<String> = v.iter().map(|d| format!("{} {} {}", d.at.format("%H:%M"), d.what.title, text(d, d.at).split(" · ").next().unwrap())).collect();
        assert_eq!(all, ["09:50 Study In 10 min", "10:00 Study Now", "11:00 Study Time's up", "11:00 Read Now", "12:00 Read Time's up"]);
        // that's one moment, so both come at once (the rest were there before)
        assert_eq!(ticks(&v[2..], at(11, 0)), ["Study Time's up, Read Now"]);
        // but not two that just start together, or with a break between them
        let mut two = vec![v[3].clone(), v[3].clone()];
        two[1].what.about = "other".into();
        assert_eq!(ticks(&two, at(11, 0)), ["Read Now", "Read Now"]);
        let mut later = v.clone();
        later[3].at = at(11, 5);
        assert_eq!(ticks(&later[2..4], at(11, 5)), ["Study Time's up", "Read Now"]);
        // one that starts now comes before one that starts later
        let c10 = Event { id: "c".into(), title: "Call".into(), start: at(11, 10), end: at(12, 0), use_default_reminders: true, ..a.clone() };
        let mut v = dues_of(&c10, &c, &s);
        v.extend(dues_of(&b, &c, &s));
        v.extend(dues_of(&a, &c, &s));
        in_order(&mut v);
        v.retain(|d| d.at == at(11, 0));
        assert_eq!(ticks(&v, at(11, 0)), ["Study Time's up, Read Now", "Call In 10 min"]);
    }

    /// Notifications that waited, for a full-screen game to end or the PC to wake up.
    #[test]
    fn late_ones() {
        let (c, mut ev) = sample();
        ev.notify_end = true;
        let s = Settings { notify_every_start: true, ..Default::default() };
        let mut v = dues_of(&ev, &c, &s);
        in_order(&mut v);
        // only the last one about it
        assert_eq!(ticks(&v, at(9, 55)), ["Study In 5 min"]);
        assert_eq!(ticks(&v, at(10, 30)), ["Study Now"]);
        assert_eq!(ticks(&v, at(11, 30)), ["Study Time's up"]);
        // nothing else tells that it's over
        ev.notify_end = false;
        assert_eq!(ticks(&dues_of(&ev, &c, &s), at(11, 30)), ["Study Ended"]);
        // others aren't skipped
        let b = Event { id: "b".into(), title: "Read".into(), ..ev.clone() };
        v.extend(dues_of(&b, &c, &Settings::default()));
        in_order(&mut v);
        assert_eq!(ticks(&v, at(10, 30)), ["Read Now", "Study Now"]);
    }
}
