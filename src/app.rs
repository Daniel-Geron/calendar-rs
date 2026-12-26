//! Application state, sync logic and the window chrome (top bar, sidebar, dialogs).

use crate::api::{Api, NO_CONNECTION};
use crate::auth;
use crate::backend::Closed;
use crate::bidi;
use crate::birthdays::{self, BIRTHDAYS_CAL};
use crate::calendars::{CalAsk, CalChange};
use crate::changes::{Changes, LIST};
use crate::config::{self, ALL_VIEWS, Cache, ClientCreds, Settings, ThemePref, View};
use crate::editor::{Editor, guest_summary, master_lines};
use crate::handoff;
use crate::inputs;
pub use crate::edits::Scope;
use crate::edits::{self, Change, Edit, Job, Later, Work};
use crate::model::*;
use crate::notify;
use crate::remind::describe_reminder;
use crate::tasks::{self, GTask, MetaChange, SchedTask, TASKS_CAL, Task, TaskList};
use crate::taskui::{TaskRef, task_ref};
use crate::theme::{self, Pal, bold, font, icon};
use crate::views;
use crate::widget;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use egui::{
    self, Align, Align2, Button, Color32, ComboBox, CornerRadius, FontId, Frame, Id, Key, Layout,
    Margin, Pos2, Rect, RichText, Sense, Stroke, TextFormat, pos2, vec2,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration as StdDuration, Instant};

const SYNC_EVERY: StdDuration = StdDuration::from_secs(5 * 60);
/// Without a connection, or when Google is busy: how often to see if it's back.
const SYNC_OFFLINE: StdDuration = StdDuration::from_millis(if cfg!(test) { 60 } else { 30_000 });
/// Coming back to the window after this long shows what's new right away.
const SYNC_RETURN: StdDuration = StdDuration::from_secs(60);
/// ...and when something couldn't be read, but Google can be reached again.
const SYNC_MISSED: StdDuration = StdDuration::from_millis(if cfg!(test) { 40 } else { 5000 });

pub enum Msg {
    /// A sound file chosen for reminders.
    SoundPicked(String),
    SignedIn(Result<auth::Grant, String>),
    /// (`mark` says if it's still up to date, see `changes.rs`.)
    Calendars { mark: u64, result: Result<Vec<Calendar>, String> },
    Events { cal_id: String, months: Vec<Ym>, generation: u64, mark: u64, result: Result<Vec<Event>, String> },
    /// `known`: what was remembered about tasks when Google was asked.
    Tasks { mark: u64, known: HashSet<String>, result: Result<(Vec<TaskList>, Vec<GTask>), String> },
    /// A change is done, or failed: its number, what it was about, and its answer.
    Changed { nr: u64, what: Vec<String>, msg: Box<Msg> },
    /// Changes wait for something.
    Waiting(Wait),
    /// An event was saved. If that failed, `draft` has what was typed; `back` tells which change it was.
    Saved { result: Result<Option<Event>, String>, back: Later, draft: Option<Box<Editor>> },
    /// What was found, and the calendars that couldn't be searched.
    Search { query: String, result: Result<(Vec<Event>, Vec<String>), String> },
    Master { key: EvKey, result: Result<Value, String> },
    CalendarsChanged(Result<String, String>),
    /// A change to tasks (number `nr`) is done. If that failed, `draft` has what was typed.
    TaskDone { nr: u64, result: Result<(), String>, draft: Option<Box<Editor>>, metas: Vec<MetaChange> },
    /// A file for that editor was picked and uploaded to Drive (None = dialog cancelled).
    /// A file was chosen for the event that's open (or none).
    FilePicked { editor: u64, file: Option<std::path::PathBuf> },
    Uploaded { editor: u64, file: std::path::PathBuf, result: Result<Attachment, String> },
    /// Day planner: a plan went into the calendar (the events it added and those it replaced).
    PlanAdded { cal: String, added: Vec<String>, removed: Vec<Event>, result: Result<(), crate::plansave::Failed> },
    /// … and out of it again.
    PlanUndone { result: Result<(), crate::plansave::Failed> },
    /// An .ics file was chosen and read (file name, its events).
    IcsPicked(Result<(String, crate::ics::Parsed), String>),
    /// Its events are in the calendar.
    Imported { cal: String, done: crate::importui::Imported },
    /// How far something is that takes a while.
    Progress(String),
    Panicked,
}

/// What a change needs before it can get through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wait {
    Connection,
    SignIn,
}

impl Msg {
    /// A change that didn't get through, but can go on later: what it waits for.
    pub fn waits_for(&self) -> Option<Wait> {
        let e = match self {
            Msg::Saved { result: Err(e), .. } | Msg::TaskDone { result: Err(e), .. } | Msg::CalendarsChanged(Err(e)) => e,
            Msg::Imported { done, .. } => done.error.as_ref()?,
            _ => return None,
        };
        crate::api::can_wait(e).then_some(if e == auth::REAUTH { Wait::SignIn } else { Wait::Connection })
    }

    /// A change that was turned down, but the same one can work in a moment.
    fn passes(&self) -> bool {
        match self {
            Msg::Saved { result: Err(e), .. } | Msg::TaskDone { result: Err(e), .. } | Msg::CalendarsChanged(Err(e)) | Msg::PlanUndone { result: Err((e, _)) } => crate::api::passes(e),
            _ => false,
        }
    }
}

pub enum AuthState {
    NoClient,
    SignedOut,
    SigningIn(Arc<AtomicBool>),
    Ready,
}

#[derive(Clone, Copy, PartialEq)]
pub enum DragMode {
    Move,
    Resize,
    /// Stretching the top edge: changes the start.
    ResizeTop,
}

#[derive(Clone)]
pub struct DragState {
    pub key: EvKey,
    pub mode: DragMode,
    pub orig_start: DateTime<Local>,
    pub orig_end: DateTime<Local>,
    pub grab_offset_min: i64,
    pub new_start: DateTime<Local>,
    pub new_end: DateTime<Local>,
    /// Dragged up out of the hours: it's all day then.
    pub to_day: Option<NaiveDate>,
}

/// Dragging an all-day / multi-day event (or a month chip) by whole days.
#[derive(Clone)]
pub struct DayDrag {
    pub key: EvKey,
    pub grab: NaiveDate,
    pub cur: NaiveDate,
    /// Dragged down into the hours: when it would be there.
    pub to: Option<(DateTime<Local>, DateTime<Local>)>,
}

/// A new event being dragged out: the minutes where the mouse was pressed and where it is now.
pub struct CreateDrag {
    pub day: NaiveDate,
    pub a: i64,
    pub b: i64,
}

/// The small window with everything on one day.
pub struct DayList {
    pub day: NaiveDate,
    pub anchor: Rect,
    pub opened: u64,
}

pub struct Popup {
    pub key: EvKey,
    pub anchor: Rect,
    pub opened: u64,
}

/// How to take back a change to events.
#[derive(Clone)]
pub struct Back {
    /// What Google has to do. (Known once the change is done there.)
    steps: Later,
    /// The calendars it's about.
    cals: Vec<String>,
    /// What was on screen before...
    show: Vec<Event>,
    /// ...instead of these (events, or all of a series).
    hide: Vec<EvKey>,
    /// Series as they were.
    masters: Vec<(EvKey, Option<Value>)>,
    said: &'static str,
}

impl Back {
    /// Takes events out again (`hide`) that weren't there before. `said`: what to say then.
    pub fn of(steps: Later, cals: Vec<String>, hide: Vec<EvKey>, said: &'static str) -> Back {
        Back { steps, cals, show: vec![], hide, masters: vec![], said }
    }
}

#[derive(Clone)]
pub enum Undo {
    Edit(Box<Back>),
    /// A change to tasks: its number, how they were, how they are, and what's remembered about them.
    Tasks { nr: u64, was: Vec<Task>, now: Vec<Task>, metas: Vec<MetaChange> },
    /// Day planner "Add to calendar": the events it added and the ones it replaced.
    Plan { cal: String, added: Vec<String>, removed: Vec<Event> },
    /// A change to the list of calendars: what takes it back.
    Calendar(CalChange),
    /// The editor, or the quick-create card (with its place), closed without saving.
    Discard(Box<Editor>, Option<Rect>),
    /// All of these, one after the other.
    Several(Vec<Undo>),
}

pub struct Toast {
    pub msg: String,
    pub at: Instant,
    /// A button that takes back the latest change (the last one in `App::undos`).
    pub undo: Option<&'static str>,
    /// It's about something on its way to Google: stays until that's done.
    pub busy: bool,
    /// It came while you were elsewhere: its time begins when you're back in this window.
    pub waits: bool,
}

/// "This event / This and following / All events" for recurring events.
pub struct ScopeDialog {
    pub ev: Event,
    pub edit: Edit,
    /// If it's about a task: how that is now (None: it's deleted). `edit` says nothing then.
    pub task: Option<SchedTask>,
    /// What can be chosen.
    pub allow: &'static [Scope],
    pub choice: Scope,
    /// The editor it was changed in, in case it can't be saved.
    pub draft: Option<Box<Editor>>,
}

pub const ANY_SCOPE: &[Scope] = &[Scope::This, Scope::Following, Scope::All];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Notifications,
    Account,
}

/// The key a shortcut is about. With a Hebrew keyboard, W types ' and / types a dot (`place`: what
/// they'd be with an English one).
fn shortcut(key: Key, place: Option<Key>) -> Key {
    match (key, place) {
        (Key::Quote, Some(Key::W)) => Key::W,
        (Key::Period, Some(Key::Slash)) => Key::Slash,
        _ => key,
    }
}

/// How long Ctrl+Z still works after a change, and for how many of them.
const UNDO_FOR: StdDuration = StdDuration::from_secs(600);
const UNDO_MOST: usize = 30;
/// How wide the sidebar is.
const SIDEBAR: f32 = 256.0;

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub focus: bool,
    pub query: String,
    pub last_query: String,
    /// When the text last changed; a full search runs once typing pauses.
    pub typed_at: Option<Instant>,
    pub results: Option<Vec<Event>>,
    /// Calendars that couldn't be searched.
    pub missing: Vec<String>,
    pub running: bool,
}

pub enum Modal {
    Settings,
    Help,
    GoTo { month: NaiveDate, text: String },
    Calendar(CalAsk),
    Labels,
    Planner,
    /// Events read from an .ics file, waiting for a calendar to go into.
    Import { name: String, items: Vec<crate::ics::Item>, skipped: usize, cal: String },
    Holidays,
}

impl Modal {
    /// What was typed in it would be lost.
    fn typed_in(&self) -> bool {
        match self {
            Modal::GoTo { .. } => false,
            Modal::Calendar(CalAsk::New { name: t } | CalAsk::Subscribe { id: t }) => !t.trim().is_empty(),
            _ => true,
        }
    }
}

#[derive(Clone)]
pub enum Action {
    Popup(EvKey, Rect),
    /// A click or drag (`drag`) on empty space, drawn at `anchor`.
    New { start: DateTime<Local>, end: DateTime<Local>, all_day: bool, anchor: Rect, drag: bool },
    GoDay(NaiveDate),
    /// The month view of the month `NaiveDate` is in (clicking a month name in the year view).
    GoMonth(NaiveDate),
    /// Everything on that day, in a small window at that place.
    ShowDay(NaiveDate, Rect),
    Reschedule { key: EvKey, start: DateTime<Local>, end: DateTime<Local>, all_day: bool },
    MoveDays { key: EvKey, days: i64 },
    Recolor(EvKey, Option<String>),
    Duplicate(EvKey),
    ToTask(EvKey),
    Delete(EvKey),
    Edit(EvKey),
    /// A click on a task's circle: it's done (or not, after all).
    Tick(EvKey),
}

pub struct App {
    pub ctx: egui::Context,
    pub tx: mpsc::Sender<Msg>,
    pub rx: mpsc::Receiver<Msg>,
    pub client: Option<ClientCreds>,
    pub api: Option<Arc<Api>>,
    pub auth: AuthState,
    /// The connection whose sign-in has expired. Changes that wait for a new one use it.
    expired: Option<Arc<Api>>,
    /// Whose calendar this was (its id), until it's clear who has signed in again.
    whose: Option<String>,
    pub demo: bool,
    pub settings: Settings,
    pub calendars: Vec<Calendar>,
    pub buckets: HashMap<(String, Ym), Vec<Event>>,
    pub loaded: HashSet<(String, Ym)>,
    pub pending: HashSet<(String, Ym)>,
    /// Months that were read since the app started (`loaded` forgets them at every sync).
    pub fetched: HashSet<(String, Ym)>,
    pub generation: u64,
    pub cursor: NaiveDate,
    pub today: NaiveDate,
    pub mini: NaiveDate,
    pub popup: Option<Popup>,
    /// An event whose card opens when it's drawn.
    pub looking: Option<handoff::Looking>,
    pub editor: Option<Editor>,
    pub quick: Option<crate::quick::Quick>,
    pub drag: Option<DragState>,
    pub create_drag: Option<CreateDrag>,
    pub day_drag: Option<DayDrag>,
    /// Dragging over empty days to make something on all of them: from one to the other.
    pub create_days: Option<(NaiveDate, NaiveDate)>,
    pub day_list: Option<DayList>,
    /// All the all-day events are shown, not just the first rows.
    pub strip_open: bool,
    /// How many days the schedule shows.
    pub agenda_days: i64,
    pub toast: Option<Toast>,
    /// Changes that can be undone, the latest last.
    pub undos: Vec<(Undo, Instant)>,
    /// Those that are on their way to Google, by the number of that change, and the one that's
    /// just being done.
    undoing: HashMap<u64, Undo>,
    pub undo_now: Option<Undo>,
    /// Changes on their way to Google.
    pub changes: Changes,
    /// The window was closed with changes that can't be sent, and the user knows.
    told_unsent: bool,
    /// ...or with something in this draft, and they know since then.
    told_draft: Option<(u64, Instant)>,
    #[cfg(test)]
    pub sent: Vec<Work>,
    /// Gets the changes to events in tests.
    #[cfg(test)]
    pub google: Option<Arc<crate::edittest::Pretend>>,
    settings_tab: SettingsTab,
    /// How far the hour grid is scrolled (to keep the time under the mouse when zooming).
    pub grid_offset: f32,
    /// The next quick card opens as a task (chosen from the right-click menu on the grid).
    pub new_as_task: bool,
    /// The empty place that was right-clicked: its day, and its minute if it's in the hours.
    pub menu_slot: Option<(NaiveDate, Option<i64>)>,
    /// Scrolling over the month view changes the month: wheel distance so far, last change.
    pub wheel_acc: f32,
    pub wheel_at: Option<Instant>,
    pub last_sync: Instant,
    pub scroll_to_now: bool,
    pub busy: usize,
    pub planner: Option<crate::planui::PlanUi>,
    /// The calendar a plan is on its way to. What Google says about that one is out of date
    /// until it's there.
    pub plan_cal: Option<String>,
    /// A change didn't reach Google.
    pub unsaved: bool,
    /// The last background fetch failed for lack of a connection (shown once, not every sync).
    pub offline: bool,
    /// Something couldn't be read at the last sync, for lack of a connection or since Google was busy.
    pub missed: bool,
    /// ...and that Google was busy was said already (once, not every sync).
    told_busy: bool,
    pub actions: Vec<Action>,
    pub pal: Pal,
    pub frame_nr: u64,
    /// The window had the keyboard in the last frame.
    had_focus: bool,
    /// Whether notifications were on when the settings were last read or saved: they can also be
    /// switched off from the tray.
    notifications_were: bool,
    /// A text box had focus at the end of the last frame (egui drops focus on Esc before
    /// the app sees the key, so this is how we know Esc was pressed while typing).
    was_typing: bool,
    /// Series masters (raw JSON) by (calendar, recurringEventId).
    pub masters: HashMap<EvKey, Value>,
    pub master_pending: HashSet<EvKey>,
    pub scope: Option<ScopeDialog>,
    /// The dialog was already on screen last frame (so a key press is meant for it).
    pub scope_shown: bool,
    pub search: Search,
    pub modal: Option<Modal>,
    pub gtasks: Vec<GTask>,
    pub task_lists: Vec<TaskList>,
    /// Tasks waiting for their time before they go to Google Tasks.
    pub schedule: Vec<SchedTask>,
    pub schedule_checked: Instant,
    /// Times and repeat rules of Google tasks, which the Tasks API doesn't provide.
    pub task_meta: tasks::Metas,
    pub task_ids: tasks::TaskIds,
    /// The number of the latest change to tasks, and whether that's through.
    pub task_nr: u64,
    pub task_done: Option<Arc<AtomicBool>>,
    /// Changes that are only about new tasks, and not through.
    pub unsent: HashSet<u64>,
    /// The next change to events is only made if this one worked.
    needs: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    pub asked: Vec<tasks::Ask>,
    /// Missing permission / disabled API, shown as a banner.
    pub api_notice: Option<String>,
    pub notice_dismissed: bool,
}

/// How much room the buttons on the left of the top bar take.
const TOP_LEFT: f32 = 262.0;

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        theme::setup_fonts(&ctx);
        theme::setup_style(&ctx);
        let settings = Settings::load();
        apply_theme(&ctx, settings.theme);

        let (tx, rx) = mpsc::channel();
        let today = right_now().date_naive();
        let demo = config::demo();
        let client = config::load_client();

        let mut app = Self {
            notifications_were: settings.notifications,
            ctx: ctx.clone(),
            tx,
            rx,
            client: client.clone(),
            api: None,
            auth: AuthState::NoClient,
            expired: None,
            whose: None,
            demo,
            settings,
            calendars: vec![],
            buckets: HashMap::new(),
            loaded: HashSet::new(),
            pending: HashSet::new(),
            fetched: HashSet::new(),
            generation: 0,
            cursor: today,
            today,
            mini: month_start(ym_of(today)),
            popup: None,
            looking: None,
            editor: None,
            drag: None,
            create_drag: None,
            quick: None,
            scope_shown: false,
            day_drag: None,
            create_days: None,
            day_list: None,
            strip_open: false,
            agenda_days: views::AGENDA_DAYS,
            toast: None,
            undos: vec![],
            undoing: HashMap::new(),
            undo_now: None,
            changes: Changes::default(),
            told_unsent: false,
            told_draft: None,
            #[cfg(test)]
            sent: vec![],
            #[cfg(test)]
            google: None,
            settings_tab: SettingsTab::General,
            grid_offset: 0.0,
            new_as_task: false,
            menu_slot: None,
            wheel_acc: 0.0,
            wheel_at: None,
            last_sync: Instant::now(),
            scroll_to_now: true,
            busy: 0,
            planner: None,
            unsaved: false,
            plan_cal: None,
            offline: false,
            missed: false,
            told_busy: false,
            actions: vec![],
            pal: theme::pal(false),
            frame_nr: 0,
            had_focus: true,
            was_typing: false,
            masters: HashMap::new(),
            master_pending: HashSet::new(),
            scope: None,
            search: Search::default(),
            modal: None,
            gtasks: vec![],
            task_lists: vec![],
            schedule: vec![],
            schedule_checked: Instant::now(),
            task_meta: HashMap::new(),
            task_ids: tasks::TaskIds::default(),
            task_nr: 0,
            task_done: None,
            unsent: HashSet::new(),
            needs: None,
            #[cfg(test)]
            asked: vec![],
            api_notice: None,
            notice_dismissed: false,
        };

        if demo {
            crate::demo::fill(&mut app);
            app.auth = AuthState::Ready;
            return app;
        }

        handoff::listen(&ctx);
        let cache = Cache::load();
        app.calendars = cache.calendars;
        for (cal, ym, evs) in cache.buckets {
            app.buckets.insert((cal, ym), evs);
        }
        app.auth = match (client, auth::stored_refresh_token()) {
            (None, _) => AuthState::NoClient,
            (Some(c), Some(r)) => {
                app.api = Some(Arc::new(Api::new(c, r, None)));
                AuthState::Ready
            }
            (Some(_), None) => AuthState::SignedOut,
        };
        if matches!(app.auth, AuthState::Ready) {
            app.refresh();
            let on = app.settings.notifications;
            std::thread::spawn(move || notify::apply(on));
        }
        app
    }

    // ------------------------------------------------------------------ data

    pub fn cal(&self, id: &str) -> Option<&Calendar> {
        self.calendars.iter().find(|c| c.id == id)
    }

    pub fn cal_visible(&self, c: &Calendar) -> bool {
        self.settings.cal_visible.get(&c.id).copied().unwrap_or(c.selected)
    }

    pub fn ev_color(&self, e: &Event) -> Color32 {
        e.color_id
            .as_deref()
            .and_then(event_color)
            .or_else(|| self.cal(&e.cal_id).map(|c| rgb(c.color)))
            .unwrap_or(Color32::from_rgb(0x03, 0x9b, 0xe5))
    }

    pub fn writable(&self, e: &Event) -> bool {
        if e.cal_id == TASKS_CAL {
            // tasks can be dragged to another day or time (not upcoming repeats)
            return matches!(task_ref(&e.id), Some(TaskRef::Google { .. } | TaskRef::Sched { .. }));
        }
        e.cal_id == BIRTHDAYS_CAL || self.cal(&e.cal_id).map(|c| c.writable).unwrap_or(false)
    }

    /// It can be dragged to another time. (Not a birthday: that would be all of them, every year.)
    pub fn movable(&self, e: &Event) -> bool {
        self.writable(e) && !e.birthday()
    }

    /// All visible events touching the inclusive date range, de-duplicated and sorted.
    pub fn events_between(&self, from: NaiveDate, to: NaiveDate) -> Vec<Event> {
        let mut seen = HashSet::new();
        let mut out = vec![];
        let months = months_between(from, to);
        for c in &self.calendars {
            if !self.cal_visible(c) {
                continue;
            }
            for ym in &months {
                if let Some(b) = self.buckets.get(&(c.id.clone(), *ym)) {
                    for e in b {
                        if e.start_date() <= to
                            && e.last_date() >= from
                            && (self.settings.show_declined || !e.declined())
                            && seen.insert(e.key())
                        {
                            out.push(e.clone());
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.is_long()
                .cmp(&a.is_long())
                .then(a.start.cmp(&b.start))
                .then((b.end - b.start).cmp(&(a.end - a.start)))
                .then(a.title.cmp(&b.title))
        });
        out
    }

    /// How many events and tasks each day has (for the year view).
    pub fn day_counts(&self, from: NaiveDate, to: NaiveDate) -> HashMap<NaiveDate, usize> {
        let mut seen = HashSet::new();
        let mut out = HashMap::new();
        let months = months_between(from, to);
        for c in self.calendars.iter().filter(|c| self.cal_visible(c)) {
            for e in months.iter().filter_map(|ym| self.buckets.get(&(c.id.clone(), *ym))).flatten() {
                if (!self.settings.show_declined && e.declined()) || !seen.insert((&e.cal_id, &e.id)) {
                    continue;
                }
                let (mut d, last) = (e.start_date().max(from), e.last_date().min(to));
                while d <= last {
                    *out.entry(d).or_insert(0) += 1;
                    d += Duration::days(1);
                }
            }
        }
        out
    }

    pub fn find_event(&self, key: &EvKey) -> Option<Event> {
        self.buckets
            .iter()
            .filter(|((c, _), _)| *c == key.0)
            .find_map(|(_, v)| v.iter().find(|e| e.id == key.1).cloned())
    }

    pub fn remove_local(&mut self, key: &EvKey) {
        for ((c, _), v) in self.buckets.iter_mut() {
            if *c == key.0 {
                v.retain(|e| e.id != key.1);
            }
        }
    }

    /// Removes the occurrences of `ev`'s series (from `from` on, or all).
    fn remove_series_local(&mut self, ev: &Event, from: Option<DateTime<Local>>) {
        let Some(sid) = &ev.recurring_event_id else { return };
        for ((c, _), v) in self.buckets.iter_mut() {
            if *c == ev.cal_id {
                v.retain(|e| !in_series(e, sid, from));
            }
        }
    }

    /// Removes an event, or all occurrences if it's a series.
    fn remove_with_series(&mut self, key: &EvKey) {
        for ((c, _), v) in self.buckets.iter_mut() {
            if *c == key.0 {
                v.retain(|e| e.id != key.1 && !in_series(e, &key.1, None));
            }
        }
    }

    pub fn insert_local(&mut self, ev: Event) {
        self.remove_local(&ev.key());
        for ym in months_between(ev.start_date(), ev.last_date()) {
            self.buckets.entry((ev.cal_id.clone(), ym)).or_default().push(ev.clone());
        }
    }

    pub fn visible_range(&self) -> (NaiveDate, NaiveDate) {
        let c = self.cursor;
        match self.settings.view {
            View::Day => (c, c),
            View::FourDays => {
                let days = self.visible_days();
                (days[0], days[days.len() - 1])
            }
            View::Week => {
                let s = week_start(c, self.settings.week_starts_monday);
                (s, s + Duration::days(6))
            }
            View::Month => {
                let (s, weeks) = self.month_grid();
                (s, s + Duration::days(weeks as i64 * 7 - 1))
            }
            View::Year => (
                NaiveDate::from_ymd_opt(c.year(), 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(c.year(), 12, 31).unwrap(),
            ),
            View::Schedule => (c, c + Duration::days(self.agenda_days - 1)),
        }
    }

    /// Minutes a new event lasts: the default length, a little shorter with "Speedy meetings"
    /// (5 minutes for events up to half an hour, 10 for longer ones, as in Google Calendar).
    pub fn new_event_len(&self) -> i64 {
        let d = self.settings.default_duration as i64;
        match (self.settings.speedy, d) {
            (false, _) => d,
            (true, ..=30) => d - 5,
            (true, _) => d - 10,
        }
    }

    /// Days in the custom view (`X`).
    pub fn custom_len(&self) -> i64 {
        self.settings.custom_days.clamp(2, 28) as i64
    }

    /// The custom view shows weeks laid out like the month view (2 to 4 weeks).
    pub fn custom_weeks(&self) -> bool {
        self.settings.view == View::FourDays && self.custom_len() >= 14
    }

    pub fn view_label(&self, v: View) -> String {
        if v == View::FourDays { config::custom_label(self.custom_len() as u32) } else { v.label().to_string() }
    }

    /// Not a day of a weekend, or those are shown, too.
    pub fn shows(&self, d: NaiveDate) -> bool {
        self.settings.show_weekends || !is_weekend(d)
    }

    pub fn visible_days(&self) -> Vec<NaiveDate> {
        let from = |s: NaiveDate| (0..).map(move |i| s + Duration::days(i));
        let week = week_start(self.cursor, self.settings.week_starts_monday);
        match self.settings.view {
            View::Day => vec![self.cursor],
            // a few days from the selected one, or whole weeks
            View::FourDays if !self.custom_weeks() => from(self.cursor).filter(|d| self.shows(*d)).take(self.custom_len() as usize).collect(),
            View::FourDays => from(week).take(self.custom_len() as usize).filter(|d| self.shows(*d)).collect(),
            _ => from(week).take(7).filter(|d| self.shows(*d)).collect(),
        }
    }

    /// The first day in the month view, and how many weeks it has.
    pub fn month_grid(&self) -> (NaiveDate, usize) {
        views::month_grid(self.cursor, self.settings.week_starts_monday, self.settings.show_weekends)
    }

    /// As many days as the custom view shows, right before or after those: the first of them.
    fn days_beside(&self, dir: i32) -> NaiveDate {
        let days = self.visible_days();
        let (from, skip) = if dir > 0 { (days[days.len() - 1], 0) } else { (days[0], days.len() - 1) };
        (1..).map(|i| from + Duration::days(i * dir as i64)).filter(|d| self.shows(*d)).nth(skip).unwrap_or(from)
    }

    pub fn default_cal(&self) -> Option<String> {
        self.calendars
            .iter()
            .find(|c| c.primary && c.writable)
            .or_else(|| self.calendars.iter().find(|c| c.writable))
            .map(|c| c.id.clone())
    }

    // ------------------------------------------------------------------ sync

    pub fn spawn(&mut self, f: impl FnOnce(&Api) -> Msg + Send + 'static) {
        let Some(api) = self.api.clone() else { return };
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.busy += 1;
        config::in_background(move || {
            let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&api)))
                .unwrap_or(Msg::Panicked);
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    pub fn refresh(&mut self) {
        self.last_sync = Instant::now();
        if self.api.is_none() {
            return;
        }
        if !std::mem::take(&mut self.missed) {
            self.told_busy = false;
        }
        self.try_changes();
        self.loaded.clear();
        self.pending.clear();
        self.masters.clear();
        self.generation += 1;
        self.read_calendars();
        self.refresh_tasks();
    }

    /// Changes and files that wait can go on, unless it isn't clear yet who has signed in.
    fn try_changes(&mut self) {
        if self.whose.is_none() {
            self.changes.try_again();
            self.upload_again();
        }
    }

    /// The user asks for it: if Google is still busy, they want to know.
    pub fn refresh_now(&mut self) {
        self.told_busy = false;
        self.refresh();
    }

    fn read_calendars(&mut self) {
        let mark = self.changes.mark(LIST);
        self.spawn(move |api| Msg::Calendars { mark, result: api.calendars() });
    }

    /// Sends a change to Google, after the ones before it. It's about `what`: calendars, the
    /// tasks (`TASKS_CAL`) or the list of calendars (`LIST`). Without a connection `f` is called
    /// again later.
    pub fn change(&mut self, what: Vec<String>, f: impl Fn(&Api) -> Msg + Send + 'static) {
        let Some(api) = self.api.clone() else { return };
        let nr = self.changes.add(what, &self.tx, &self.ctx, Box::new(move || f(&api)));
        self.undoing.extend(self.undo_now.clone().map(|u| (nr, u)));
    }

    /// Something was changed at Google: what's here may be old.
    fn read_again(&mut self, what: &str) {
        match what {
            LIST => self.read_calendars(),
            TASKS_CAL => self.refresh_tasks(),
            cal => {
                self.loaded.retain(|(c, _)| c != cal);
                self.masters.retain(|(c, _), _| c != cal);
            }
        }
    }

    /// Fetch any months the current view (and the planner) needs that we don't have yet.
    fn ensure_loaded(&mut self) {
        if self.api.is_none() || self.calendars.is_empty() {
            return;
        }
        let (a, b) = self.visible_range();
        let mut need = months_between(a, b);
        need.insert(0, prev_ym(ym_of(a)));
        need.push(next_ym(ym_of(b)));
        let cals: Vec<String> = self
            .calendars
            .iter()
            .filter(|c| self.cal_visible(c))
            .map(|c| c.id.clone())
            .collect();
        self.load_months(cals, need);
        if let Some(p) = self.planner.as_ref().filter(|_| matches!(self.modal, Some(Modal::Planner))) {
            let (cals, need) = self.plan_needs(p);
            self.load_months(cals, need);
        }
    }

    /// Fetches months (in order) of some calendars, except those that are here or on their way.
    fn load_months(&mut self, cals: Vec<String>, need: Vec<Ym>) {
        for cal in cals {
            // (while something is on its way there, what Google says is old)
            if cal == TASKS_CAL || self.changes.busy(&cal) {
                continue;
            }
            let missing: Vec<Ym> = need
                .iter()
                .copied()
                .filter(|m| {
                    let k = (cal.clone(), *m);
                    !self.loaded.contains(&k) && !self.pending.contains(&k)
                })
                .collect();
            if missing.is_empty() {
                continue;
            }
            let (lo, hi) = (missing[0], *missing.last().unwrap());
            let mut months = vec![];
            let mut m = lo;
            while m <= hi {
                months.push(m);
                m = next_ym(m);
            }
            for m in &months {
                self.pending.insert((cal.clone(), *m));
            }
            let tmin = local_midnight(month_start(lo)).with_timezone(&Utc);
            let tmax = local_midnight(month_start(next_ym(hi))).with_timezone(&Utc);
            let (generation, mark) = (self.generation, self.changes.mark(&cal));
            self.spawn(move |api| {
                let result = api.events(&cal, tmin, tmax);
                Msg::Events { cal_id: cal, months, generation, mark, result }
            });
        }
    }

    fn handle(&mut self, msg: Msg) {
        // (these don't come from `spawn`)
        if !matches!(msg, Msg::SignedIn(_) | Msg::IcsPicked(_) | Msg::SoundPicked(_) | Msg::FilePicked { .. } | Msg::Changed { .. } | Msg::Waiting(_)) {
            self.busy = self.busy.saturating_sub(1);
        }
        let (waited, n) = (self.changes.waiting, self.changes.count());
        let reached_google = match &msg {
            Msg::Calendars { result: Ok(_), .. } | Msg::Tasks { result: Ok(_), .. } | Msg::Events { result: Ok(_), .. } => true,
            Msg::Changed { .. } => waited,
            _ => false,
        };
        if reached_google && self.offline {
            self.offline = false;
            self.told_unsent = false;
            self.mention(match n {
                0 => "Back online".into(),
                1 if matches!(msg, Msg::Changed { .. }) => "Back online. Your change is saved.".to_string(),
                1 => "Back online. Saving your change.".into(),
                n => format!("Back online. Saving your {n} changes."),
            });
            self.try_changes();
        }
        self.take(msg);
    }

    fn take(&mut self, msg: Msg) {
        match msg {
            Msg::Changed { nr, what, msg } => {
                self.changes.done(&what);
                for w in what.iter().filter(|w| !self.changes.busy(w)).cloned().collect::<Vec<_>>() {
                    self.read_again(&w);
                }
                let again = self.undoing.remove(&nr).filter(|_| msg.passes());
                self.take(*msg);
                if let Some(u) = again {
                    // (or the next Ctrl+Z would take back the change before it instead)
                    self.undos.push((u, Instant::now()));
                    self.toast.iter_mut().for_each(|t| (t.msg, t.undo) = (t.msg.replacen("Couldn't save", "Couldn't undo", 1), Some("Undo")));
                }
            }
            Msg::Waiting(Wait::SignIn) => {
                self.changes.waiting = true;
                self.on_error(auth::REAUTH.into());
            }
            Msg::Waiting(Wait::Connection) => {
                if !self.changes.waiting {
                    self.changes.waiting = true;
                    self.offline = true;
                    let undo = self.toast.as_ref().and_then(|t| t.undo);
                    self.notify("No internet connection. Your change is kept here, and saved as soon as it's back.".into());
                    self.toast.iter_mut().for_each(|t| t.undo = undo);
                }
            }
            Msg::SignedIn(r) => match r {
                Ok(g) => {
                    self.toast = None; // (that's settled)
                    if let Err(e) = auth::store_refresh_token(&g.refresh) {
                        self.notify(e);
                    }
                    let client = self.client.clone().expect("client");
                    let new = Api::new(client, g.refresh, Some((g.access, g.expires_in)));
                    self.api = Some(match self.expired.take() {
                        Some(api) => {
                            api.renew(new);
                            api
                        }
                        None => Arc::new(new),
                    });
                    self.whose = self.whose.take().or_else(|| primary(&self.calendars));
                    self.told_unsent = false;
                    self.auth = AuthState::Ready;
                    self.api_notice = None;
                    self.notice_dismissed = false;
                    self.scroll_to_now = true;
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.refresh();
                    let on = self.settings.notifications;
                    std::thread::spawn(move || notify::apply(on));
                }
                Err(e) => {
                    if !matches!(&self.auth, AuthState::SigningIn(c) if c.load(Ordering::Relaxed)) {
                        self.notify(e);
                    }
                    self.auth = AuthState::SignedOut;
                    if self.api.is_some() {
                        // ("Reconnect": the sign-in from before is still good)
                        self.auth = AuthState::Ready;
                        self.refresh();
                    }
                }
            },
            // (if it isn't up to date it's read again when the changes are through)
            Msg::Calendars { result: Ok(cals), .. } if self.someone_else(&cals) => {}
            Msg::Calendars { mark, result } => match result {
                Ok(_) if !self.changes.fresh(LIST, mark) => {}
                Ok(mut cals) => {
                    birthdays::paint(&mut cals, self.settings.birthdays_color);
                    self.calendars = cals;
                    self.ensure_tasks_calendar();
                    // (saved by a version that didn't list them apart)
                    self.buckets.values_mut().for_each(|v| birthdays::apart(&self.calendars, v));
                }
                Err(e) => self.read_failed(e),
            },
            Msg::Events { cal_id, months, generation, mark, result } => {
                if generation != self.generation {
                    return;
                }
                months.iter().for_each(|m| _ = self.pending.remove(&(cal_id.clone(), *m)));
                if result.is_ok() && !self.changes.fresh(&cal_id, mark) {
                    return;
                }
                // (also if it failed: once per sync is enough)
                self.loaded.extend(months.iter().map(|m| (cal_id.clone(), *m)));
                match result {
                    Ok(mut evs) => {
                        birthdays::apart(&self.calendars, &mut evs);
                        self.fetched.extend(months.iter().map(|m| (cal_id.clone(), *m)));
                        for m in months {
                            let s = month_start(m);
                            let e = month_start(next_ym(m)) - Duration::days(1);
                            let v: Vec<Event> = evs
                                .iter()
                                .filter(|x| x.start_date() <= e && x.last_date() >= s)
                                .cloned()
                                .collect();
                            self.buckets.insert((cal_id.clone(), m), v);
                        }
                    }
                    Err(e) => self.read_failed(e),
                }
            }
            Msg::Saved { result, back, draft } => match result {
                Ok(ev) => {
                    // (with more changes on their way, the screen is ahead of this)
                    if let Some(ev) = ev.filter(|e| !self.changes.busy(&e.cal_id)) {
                        self.insert_local(ev);
                    }
                    notify::poke_agent();
                }
                Err(e) => self.change_failed(e, draft, |u| matches!(u, Undo::Edit(b) if Arc::ptr_eq(&b.steps, &back))),
            },
            Msg::Search { query, result } => {
                if query != self.search.last_query {
                    return;
                }
                self.search.running = false;
                match result {
                    Ok((mut v, missing)) => {
                        birthdays::apart(&self.calendars, &mut v);
                        v.extend(self.task_matches(&query));
                        self.search.results = Some(v);
                        self.search.missing = missing;
                    }
                    Err(e) => {
                        self.search.missing = vec!["Google Calendar. These are from the months that are here".into()];
                        self.on_error(e);
                    }
                }
            }
            Msg::Master { key, result } => {
                self.master_pending.remove(&key);
                if let Ok(v) = result {
                    self.masters.insert(key, v);
                }
            }
            Msg::CalendarsChanged(r) => match r {
                Ok(m) => {
                    if !m.is_empty() {
                        self.notify(m);
                    }
                    notify::poke_agent();
                }
                Err(e) => self.save_failed(e),
            },
            Msg::Tasks { mark, known, result } => match result {
                Ok(_) if !self.changes.fresh(TASKS_CAL, mark) => {}
                Ok((lists, tasks)) => self.on_tasks(lists, tasks, &known),
                Err(e) => self.read_failed(e),
            },
            Msg::TaskDone { nr, result, draft, metas } => {
                self.unsent.remove(&nr);
                match result {
                    Ok(()) => notify::poke_agent(),
                    Err(e) => {
                        self.forget_metas(&metas);
                        self.change_failed(e, draft, |u| matches!(u, Undo::Tasks { nr: n, .. } if *n == nr));
                    }
                }
            }
            Msg::FilePicked { editor, file } => self.on_file_picked(editor, file),
            Msg::Uploaded { editor, file, result } => self.on_uploaded(editor, file, result),
            Msg::PlanAdded { cal, added, removed, result } => self.on_plan_added(cal, added, removed, result),
            Msg::PlanUndone { result } => self.on_plan_undone(result),
            Msg::Panicked => self.notify("Something went wrong talking to Google.".into()),
            Msg::IcsPicked(r) => self.on_ics_picked(r),
            Msg::Imported { cal, done } => self.on_imported(cal, done),
            Msg::Progress(s) => self.toast.iter_mut().filter(|t| t.busy).for_each(|t| t.msg = s.clone()),
            Msg::SoundPicked(path) => {
                self.settings.notify_sound_file = path;
                self.settings.notify_sound_kind = crate::config::NotifySound::Custom;
                self.save_settings();
                crate::sound::play(&self.settings, false);
            }
        }
    }

    /// A change was turned down. `which` it was: that can't be undone. `draft`: what was typed.
    fn change_failed(&mut self, e: String, draft: Option<Box<Editor>>, which: impl Fn(&Undo) -> bool) {
        for (u, _) in &mut self.undos {
            if let Undo::Several(v) = u {
                // (those made after it needed it)
                if let Some(i) = v.iter().position(&which) {
                    v.drain(..=i);
                }
            }
        }
        self.undos.retain(|(u, _)| !matches!(u, Undo::Several(v) if v.is_empty()) && !which(u));
        self.save_failed(e);
        if let Some(ed) = draft.filter(|_| self.editor.is_none()) {
            self.undos.push((Undo::Discard(ed, None), Instant::now()));
            self.toast.iter_mut().for_each(|t| t.undo = Some("Open again"));
        }
    }

    /// A change the user made didn't reach Google: always say so, even if already offline.
    pub fn save_failed(&mut self, e: String) {
        self.unsaved = true;
        if e.starts_with(NO_CONNECTION) {
            self.offline = true;
            self.notify("Couldn't save: no internet connection. Try again when you're back online.".into());
        } else if let status @ 1.. = crate::api::status_of(&e) {
            self.notify(match status {
                404 | 410 => "Couldn't save: it isn't there any more. Was it deleted somewhere else?".into(),
                _ if crate::api::is_busy(status, &e) => "Couldn't save: Google is busy right now. Try again in a moment.".into(),
                _ => format!("Couldn't save. {e}"),
            });
        } else {
            self.needs_permission(&e, "Couldn't save");
            self.on_error(e);
        }
    }

    /// Something someone did needs a permission that's missing: say so, even after a "Not now".
    pub fn needs_permission(&mut self, e: &str, what: &str) {
        let why = match () {
            _ if e == crate::api::NEED_SCOPE => "a permission from Google is missing".to_string(),
            _ if e.starts_with(crate::api::API_OFF) => format!("{} is turned off", crate::api::api_name(e)),
            _ => return,
        };
        self.notice_dismissed = false;
        self.notify(format!("{what}: {why}."));
    }

    /// Something couldn't be read. If trying again can help, that's before long.
    fn read_failed(&mut self, e: String) {
        let passes = crate::api::passes(&e);
        self.missed |= passes;
        if !passes || e.starts_with(NO_CONNECTION) {
            self.on_error(e);
        } else if !std::mem::replace(&mut self.told_busy, true) {
            self.mention("Google is busy right now. What's missing comes in a moment.".into());
        }
    }

    pub fn on_error(&mut self, e: String) {
        if e == crate::api::NEED_SCOPE || e.starts_with(crate::api::API_OFF) {
            if !self.notice_dismissed {
                self.api_notice = Some(e);
            }
            return;
        }
        if e.starts_with(NO_CONNECTION) {
            // background syncs keep failing while offline: say it once
            if !self.offline {
                self.offline = true;
                self.mention("You're offline. Showing saved events.".into());
            }
            return;
        }
        if e == auth::REAUTH {
            // (everything on its way fails like this, maybe even after a new sign-in)
            self.missed |= self.api.is_some();
            if let Some(api) = self.api.take_if(|a| a.ended()) {
                auth::clear_refresh_token();
                self.toast = None; // (the page to sign in says it)
                self.expired = Some(api);
                self.whose = self.whose.take().or_else(|| primary(&self.calendars));
                if matches!(self.auth, AuthState::Ready) {
                    self.auth = AuthState::SignedOut;
                }
            }
            return;
        }
        self.notify(e);
    }

    /// Someone has signed in again, and these are their calendars. If it's the same account, the
    /// changes that waited go on. If not, nothing here is theirs.
    fn someone_else(&mut self, cals: &[Calendar]) -> bool {
        let Some(was) = self.whose.take() else { return false };
        let (n, waiting) = (self.changes.count(), self.changes.waiting);
        if primary(cals) == Some(was) {
            if n > 0 && waiting {
                self.mention(if n == 1 { "Signed in again. Saving your change.".into() } else { format!("Signed in again. Saving your {n} changes.") });
            }
            self.try_changes();
            return false;
        }
        self.forget_everything();
        self.refresh();
        if n > 0 {
            self.notify("This is another Google account, so what you changed last wasn't saved.".into());
        }
        true
    }

    pub fn notify(&mut self, s: String) {
        self.toast = Some(Toast { msg: s, at: Instant::now(), undo: None, busy: false, waits: !self.had_focus });
    }

    /// Something about the connection. It doesn't hide the answer to what someone did.
    fn mention(&mut self, s: String) {
        let same = |t: &Toast| ["You're offline", "No internet connection", "Google is busy", "Back online"].iter().any(|x| t.msg.starts_with(x));
        if self.toast.as_ref().is_none_or(same) {
            self.notify(s);
            self.toast.iter_mut().for_each(|t| t.waits = false);
        }
    }

    pub fn notify_busy(&mut self, s: String) {
        self.notify(s);
        self.toast.iter_mut().for_each(|t| t.busy = true);
    }

    pub fn notify_undo(&mut self, s: &str, undo: Undo) {
        self.undos.push((undo, Instant::now()));
        if self.undos.len() > UNDO_MOST {
            self.undos.remove(0);
        }
        self.toast = Some(Toast { msg: s.into(), at: Instant::now(), undo: Some("Undo"), busy: false, waits: !self.had_focus });
    }

    /// A change that can't be undone was made, so Ctrl+Z must not undo an older one instead.
    pub fn forget_undo(&mut self) {
        self.undos.clear();
        self.undoing.clear();
        if self.toast.as_ref().is_some_and(|t| t.undo.is_some()) {
            self.toast = None;
        }
    }

    /// Ctrl+Z, or the button on the toast. (After that, the change before it is next.)
    pub fn undo_last(&mut self) {
        self.toast = None;
        match self.undos.pop().filter(|(_, at)| at.elapsed() < UNDO_FOR) {
            Some((u, _)) => self.undo(u),
            None => {
                self.undos.clear();
                self.notify("Nothing to undo".into());
            }
        }
    }

    pub fn start_sign_in(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        config::in_background(move || {
            let r = auth::sign_in(&client, &c2);
            let _ = tx.send(Msg::SignedIn(r));
            ctx.request_repaint();
        });
        self.auth = AuthState::SigningIn(cancel);
    }

    fn sign_out(&mut self) {
        if let Some(api) = self.api.take() {
            let t = api.refresh_token().to_string();
            std::thread::spawn(move || auth::revoke(&t));
        }
        auth::clear_refresh_token();
        notify::set_autostart(false);
        self.forget_everything();
        notify::stop_agent(); // (it looks whether anything is known here any more)
        self.auth = if self.client.is_some() { AuthState::SignedOut } else { AuthState::NoClient };
    }

    /// Nothing of an account stays here.
    fn forget_everything(&mut self) {
        self.changes.stop();
        (self.expired, self.whose) = (None, None);
        self.undos.clear();
        self.undoing.clear();
        self.toast = None;
        self.offline = false;
        self.gtasks.clear();
        self.task_lists.clear();
        self.unsent.clear();
        Cache::delete();
        notify::forget();
        self.calendars.clear();
        self.buckets.clear();
        self.loaded.clear();
        self.pending.clear();
        self.fetched.clear();
        self.masters.clear();
        self.generation += 1;
        self.popup = None;
        self.editor = None;
        self.quick = None;
        self.modal = None;
        self.planner = None;
        self.search = Search::default();
    }

    fn save_cache(&self) {
        if self.demo || self.api.is_none() {
            return;
        }
        let lo = ym_of(add_months(self.today, -2));
        let hi = ym_of(add_months(self.today, 3));
        let buckets = self
            .buckets
            .iter()
            .filter(|((_, ym), _)| *ym >= lo && *ym <= hi)
            .map(|((c, ym), v)| (c.clone(), *ym, v.clone()))
            .collect();
        Cache { calendars: self.calendars.clone(), buckets }.save();
    }

    // ------------------------------------------------------------------ mutations

    /// Makes a change to events, which can be undone. The screen shows it already (`back` says
    /// what was there before); this tells Google and offers Undo. `draft`: where it was typed.
    fn edit(&mut self, work: Work, said: &str, mut back: Back, draft: Option<Box<Editor>>) {
        #[cfg(test)]
        self.sent.push(work.clone());
        let job = Job::new(work);
        back.steps = job.back();
        let cals = back.cals.clone();
        self.notify_undo(said, Undo::Edit(Box::new(back)));
        self.send_edit(job, cals, draft);
    }

    fn send_edit(&mut self, job: Job, cals: Vec<String>, draft: Option<Box<Editor>>) {
        let needs = self.needs.take();
        #[cfg(test)]
        if let Some(g) = &self.google {
            let result = job.run(&**g);
            let draft = draft.filter(|_| result.is_err());
            _ = self.tx.send(Msg::Saved { result, back: job.back(), draft });
            return;
        }
        if self.demo {
            return;
        }
        self.change(cals, move |api| {
            if needs.as_ref().is_some_and(|ok| !ok.load(Ordering::Relaxed)) {
                return Msg::Saved { result: Ok(None), back: job.back(), draft: None }; // (it was said already)
            }
            let result = job.run(api);
            let draft = if result.is_err() { draft.clone() } else { None };
            Msg::Saved { result, back: job.back(), draft }
        });
    }

    /// Takes a change back.
    fn put_back(&mut self, b: Back) {
        // (something new may have got another id at Google)
        for k in b.hide.iter().chain(&edits::made(&b.steps)) {
            self.remove_with_series(k);
        }
        b.show.into_iter().for_each(|e| self.insert_local(e));
        for (k, m) in b.masters {
            match m {
                Some(m) => _ = self.masters.insert(k, m),
                None => _ = self.masters.remove(&k),
            }
        }
        self.notify(b.said.into());
        #[cfg(test)]
        self.sent.push(Work::Back(b.steps.clone()));
        self.send_edit(Job::new(Work::Back(b.steps)), b.cals, None);
    }

    fn time_zone(&self, cal: &str) -> Option<String> {
        self.cal(cal).and_then(|c| c.time_zone.clone())
    }

    /// Changes one event, or one occurrence of a series.
    pub fn change_event(&mut self, old: Event, c: &Change, said: &str, draft: Option<Box<Editor>>) {
        if c.is_empty() {
            return;
        }
        let steps = c.steps(&old, self.time_zone(&old.cal_id).as_deref());
        let mut new = c.to(&old);
        if let Some((edits::Step::Insert { body, .. }, _)) = steps.first() {
            // (one of a series can't leave it: another one like it is in that calendar)
            new.id = body["id"].as_str().unwrap_or_default().into();
            (new.recurring_event_id, new.orig_start) = (None, None);
        }
        self.remove_local(&old.key());
        let mut back = Back { steps: Later::default(), cals: vec![old.cal_id.clone()], show: vec![], hide: vec![new.key()], masters: vec![], said: "Change undone" };
        if new.cal_id != old.cal_id {
            back.cals.push(new.cal_id.clone());
            self.show_calendar(&new.cal_id);
        }
        if c.rule.as_ref().is_some_and(|r| !r.is_empty()) {
            // it's a series now
            for (key, v) in edits::after(&old.key(), &edits::raw(&old), &steps) {
                back.masters.push((key.clone(), None));
                self.show_series(key, v);
            }
        } else {
            self.insert_local(new);
        }
        back.show = vec![old];
        self.edit(Work::Steps(steps), said, back, draft);
    }

    /// Adds an event (`body`, with its id) to a calendar.
    pub fn add_event(&mut self, ev: Event, body: Value, said: &str, draft: Option<Box<Editor>>) {
        let key = ev.key();
        let removed = if ev.birthday() { "Birthday removed again" } else { "Event removed again" };
        let mut back = Back { steps: Later::default(), cals: vec![key.0.clone()], show: vec![], hide: vec![key.clone()], masters: vec![], said: removed };
        if master_lines(&body).is_empty() {
            self.insert_local(ev);
        } else {
            back.masters.push((key.clone(), None));
            self.show_series(key.clone(), body.clone());
        }
        self.show_calendar(&key.0);
        self.edit(Work::Steps(vec![edits::adding(&key.0, body)]), said, back, draft);
    }

    /// Something new is in a calendar: it should be seen.
    pub fn show_calendar(&mut self, id: &str) {
        if self.cal(id).is_some_and(|c| !self.cal_visible(c)) {
            self.settings.cal_visible.insert(id.to_string(), true);
            self.save_settings();
        }
    }

    /// Shows a series the way Google will have it, and remembers its rule.
    pub fn show_series(&mut self, key: EvKey, series: Value) {
        let (a, b) = self.local_range(&key.0);
        // (if its rule is a strange one, just the first of them until Google answers)
        let list = edits::preview(&key, &series, a, b).unwrap_or_else(|| crate::api::parse_event(&key.0, series.clone()).into_iter().collect());
        list.into_iter().for_each(|e| self.insert_local(e));
        self.masters.insert(key, series);
    }

    /// The days a calendar's events are here for.
    fn local_range(&self, cal: &str) -> (NaiveDate, NaiveDate) {
        let (a, b) = self.visible_range();
        let here = self.buckets.keys().filter(|(c, _)| c == cal).map(|(_, ym)| month_start(*ym));
        let (lo, hi) = here.fold((month_start(ym_of(a)), month_start(ym_of(b))), |(lo, hi), m| (lo.min(m), hi.max(m)));
        (lo.max(add_months(a, -14)), (add_months(hi, 1) - Duration::days(1)).min(add_months(b, 14)))
    }

    /// Asks which occurrences it's about, if it's one of a series.
    fn edit_scoped(&mut self, ev: Event, edit: Edit, allow: &'static [Scope]) {
        if let Some(sid) = &ev.recurring_event_id {
            self.fetch_master((ev.cal_id.clone(), sid.clone())); // (to show it right away)
        }
        self.popup = None;
        self.scope = Some(ScopeDialog { ev, edit, task: None, allow, choice: allow[0], draft: None });
    }

    pub fn request_reschedule(&mut self, key: EvKey, start: DateTime<Local>, end: DateTime<Local>, all_day: bool) {
        let Some(ev) = self.find_event(&key) else { return };
        if ev.cal_id == TASKS_CAL {
            return self.move_task(&ev, start, all_day);
        }
        let mut new = Event { start, end, all_day, ..ev.clone() };
        if all_day != ev.all_day && !ev.reminders.is_empty() {
            // ("10 minutes before" means something else for a whole day)
            (new.use_default_reminders, new.reminders) = (true, vec![]);
        }
        let c = Change::between(&ev, &new);
        if c.is_empty() {
            return;
        }
        if ev.recurring() {
            self.edit_scoped(ev, Edit::Change(Box::new(c)), ANY_SCOPE);
        } else {
            self.change_event(ev, &c, "Event updated", None);
        }
    }

    /// Deletes an event or a task. Asks first if it repeats (which ones?) or if others are told.
    pub fn request_delete(&mut self, key: EvKey) {
        self.popup = None;
        let ev = self.find_event(&key);
        if let Some(r) = task_ref(&key.1).filter(|_| key.0 == TASKS_CAL) {
            let repeats = matches!(&r, TaskRef::Sched { id, .. } if self.sched(id).is_some_and(|s| s.rrule.is_some()));
            return match ev.filter(|_| repeats) {
                Some(ev) => self.edit_scoped(ev, Edit::Delete, ANY_SCOPE),
                None => self.delete_task(r), // (it needn't be on any day)
            };
        }
        match ev {
            Some(ev) if ev.birthday() => self.edit_scoped(ev, Edit::Delete, &[Scope::All]),
            Some(ev) if ev.recurring() => self.edit_scoped(ev, Edit::Delete, ANY_SCOPE),
            Some(ev) if has_guests(&ev) => self.edit_scoped(ev, Edit::Delete, &[Scope::This]),
            Some(ev) => self.delete_event(ev, "Event deleted"),
            None => {}
        }
    }

    fn delete_event(&mut self, ev: Event, said: &str) {
        self.remove_local(&ev.key());
        let back = Back { steps: Later::default(), cals: vec![ev.cal_id.clone()], hide: vec![], masters: vec![], said: "Event restored", show: vec![ev.clone()] };
        self.edit(Work::Steps(vec![edits::deleting(&ev)]), said, back, None);
    }

    /// "Convert to task": saves the task made from an event, and removes that event if that's
    /// wanted. A repeating event made into a repeating task loses this and the following
    /// occurrences (the past ones stay); otherwise just this one.
    pub fn convert(&mut self, ed: &mut Editor, ev: Event) -> bool {
        let before = std::mem::take(&mut self.undos);
        let ok = self.save_task(ed);
        if ok && ed.convert_remove && self.writable(&ev) {
            self.needs = self.task_done.take(); // (it stays if the task doesn't get there)
            if ev.recurring() && ed.rule.is_some() {
                self.edit_series(ev, Edit::Delete, Scope::Following, "Converted to a task", None);
            } else {
                self.delete_event(ev, "Converted to a task");
            }
            self.needs = None;
        }
        let new = std::mem::replace(&mut self.undos, before);
        if new.len() > 1 {
            self.notify_undo("Converted to a task", Undo::Several(new.into_iter().rev().map(|x| x.0).collect()));
        } else {
            self.undos.extend(new);
        }
        ok
    }

    fn undo(&mut self, u: Undo) {
        self.undo_now = Some(u.clone());
        match u {
            Undo::Edit(b) => self.put_back(*b),
            Undo::Tasks { was, now, metas, .. } => self.undo_tasks(was, &now, &metas),
            Undo::Plan { cal, added, removed } => self.undo_plan(cal, added, removed),
            Undo::Calendar(back) => self.undo_calendar(back),
            Undo::Discard(ed, card) => self.reopen_editor(*ed, card),
            Undo::Several(v) => {
                v.into_iter().for_each(|u| self.undo(u));
                self.notify("Change undone".into());
            }
        }
        self.undo_now = None;
    }

    pub fn run_scoped(&mut self, d: ScopeDialog, scope: Scope) {
        let ev = d.ev;
        if ev.cal_id == TASKS_CAL {
            return self.change_sched(&ev, d.task.as_ref(), scope, d.draft);
        }
        match (d.edit, scope) {
            (Edit::Delete, _) if ev.birthday() && !ev.recurring() => self.delete_event(ev, "Birthday deleted"),
            (Edit::Delete, Scope::This) => self.delete_event(ev, "Event deleted"),
            (Edit::Change(c), Scope::This) => self.change_event(ev, &c, "Event updated", d.draft),
            (e, _) => {
                let said = match e {
                    Edit::Delete if ev.birthday() => "Birthday deleted",
                    Edit::Delete => "Events deleted",
                    _ => "Events updated",
                };
                self.edit_series(ev, e, scope, said, d.draft);
            }
        }
    }

    /// Changes a series, or one occurrence and those after it.
    pub fn edit_series(&mut self, ev: Event, edit: Edit, scope: Scope, said: &str, draft: Option<Box<Editor>>) {
        let Some(sid) = ev.recurring_event_id.clone() else { return };
        let (key, new_id, tz) = ((ev.cal_id.clone(), sid.clone()), edits::new_id(), self.time_zone(&ev.cal_id));
        let mut cals = vec![ev.cal_id.clone()];
        let undone = match edit {
            Edit::Delete if ev.birthday() => "Birthday restored",
            Edit::Delete => "Events restored",
            _ => "Change undone",
        };
        let mut back = Back { steps: Later::default(), cals: vec![], show: vec![], hide: vec![key.clone(), (ev.cal_id.clone(), new_id.clone())], masters: vec![], said: undone };
        let mut seen = HashSet::new();
        back.show = self.buckets.iter().filter(|((c, _), _)| *c == key.0).flat_map(|(_, v)| v).filter(|e| e.recurring_event_id.as_deref() == Some(&sid) && seen.insert(e.id.clone())).cloned().collect();
        let from = (scope == Scope::Following).then(|| ev.orig_start.unwrap_or(ev.start));
        // its rule is known (almost always, by now): show what will come of it
        let after = match self.masters.get(&key).map(|m| edits::series(m, &ev, &edit, scope, &new_id, tz.as_deref()).map(|s| edits::after(&key, m, &s))) {
            Some(Err(e)) => {
                self.notify(e);
                if let Some(ed) = draft {
                    self.editor = Some(*ed);
                }
                return;
            }
            Some(Ok(v)) => Some(v),
            None => None,
        };
        if let Edit::Change(c) = &edit {
            if let Some(to) = &c.to {
                cals.push(to.clone());
                back.hide.extend([(to.clone(), sid.clone()), (to.clone(), new_id.clone())]);
                self.show_calendar(to);
            }
        }
        match &edit {
            Edit::Change(c) if c.times.is_none() && c.rule.is_none() && c.to.is_none() => {
                for ((cal, _), v) in self.buckets.iter_mut() {
                    if *cal == ev.cal_id {
                        v.iter_mut().filter(|e| in_series(e, &sid, from)).for_each(|e| c.show(e));
                    }
                }
            }
            Edit::Change(_) => {
                // the new one, if it goes on as another; the old one's earlier days stay
                if let Some((k, v)) = after.as_ref().and_then(|v| v.last()) {
                    let (a, b) = self.local_range(&k.0);
                    if let Some(list) = edits::preview(k, v, a, b) {
                        self.remove_series_local(&ev, from);
                        list.into_iter().for_each(|e| self.insert_local(e));
                    }
                }
            }
            Edit::Delete => self.remove_series_local(&ev, from),
        }
        back.masters = vec![(key.clone(), self.masters.remove(&key))];
        for (k, v) in after.into_iter().flatten() {
            if !back.masters.iter().any(|x| x.0 == k) {
                back.masters.push((k.clone(), None));
            }
            self.masters.insert(k, v);
        }
        back.cals = cals;
        self.edit(Work::Series { ev: Box::new(ev), edit, scope, new_id, tz }, said, back, draft);
    }

    /// Answers an invitation.
    pub fn rsvp(&mut self, key: EvKey, status: &str) {
        let Some(ev) = self.find_event(&key) else { return };
        let Some(me) = ev.attendees.iter().find(|a| a.is_self) else { return };
        let answer = Some([me.email.clone(), status.to_string(), me.status.clone()]);
        let c = Change { answer, ..Default::default() };
        if ev.recurring() {
            return self.edit_scoped(ev, Edit::Change(Box::new(c)), &[Scope::This, Scope::All]);
        }
        let said = match status {
            "accepted" => "You're going",
            "declined" => "You're not going",
            _ => "You may be going",
        };
        self.change_event(ev, &c, said, None);
    }

    fn recolor(&mut self, key: EvKey, color: Option<String>) {
        let Some(ev) = self.find_event(&key).filter(|e| e.color_id != color) else { return };
        let c = Change::field("colorId", json!(color), json!(ev.color_id));
        if ev.birthday() {
            return self.change_birthday(ev, c, "Color changed", None);
        }
        if ev.recurring() {
            return self.edit_scoped(ev, Edit::Change(Box::new(c)), ANY_SCOPE);
        }
        self.change_event(ev, &c, "Color changed", None);
    }

    /// Opens the small card for an event in the next hour, next to `anchor` unless the view
    /// on screen draws the event.
    fn new_at_next_hour(&mut self, anchor: Rect) {
        let now = right_now();
        let d = self.cursor;
        let m = if d == self.today { ((minute_of_day(&now) / 60 + 1) * 60).min(23 * 60) } else { 9 * 60 };
        let s = local_at(d, m as i64);
        self.open_quick(s, s + Duration::minutes(self.new_event_len()), false, anchor);
        if let Some(q) = &mut self.quick {
            q.reveal = true;
        }
    }

    // ------------------------------------------------------------------ search

    fn run_search(&mut self) {
        let q = self.search.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.search.typed_at = None;
        self.search.last_query = q.clone();
        if self.demo {
            self.search.results = Some(self.local_matches(&q));
            return;
        }
        self.search.running = true;
        if self.search.results.is_none() {
            self.search.results = Some(vec![]);
        }
        let cals: Vec<(String, String)> = self.calendars.iter().filter(|c| self.cal_visible(c) && c.id != TASKS_CAL).map(|c| (c.id.clone(), c.name.clone())).collect();
        let min = (right_now() - Duration::days(365 * 2)).with_timezone(&Utc);
        let max = (right_now() + Duration::days(365 * 2)).with_timezone(&Utc);
        self.spawn(move |api| {
            let (mut found, mut failed) = (vec![], vec![]);
            // (a few calendars at once)
            for some in cals.chunks(6) {
                std::thread::scope(|s| {
                    let asked: Vec<_> = some.iter().map(|(id, name)| (name, s.spawn(|| api.search(id, &q, min, max)))).collect();
                    for (name, answer) in asked {
                        match answer.join().unwrap_or_else(|_| Err("Something went wrong talking to Google.".into())) {
                            Ok(v) => found.extend(v),
                            Err(e) => failed.push((name.clone(), e)),
                        }
                    }
                });
            }
            let result = match failed.first() {
                Some((_, e)) if failed.len() == cals.len() => Err(e.clone()),
                _ => Ok((found, failed.into_iter().map(|f| f.0).collect())),
            };
            Msg::Search { query: q, result }
        });
    }

    /// Search-as-you-type: shows matches among the loaded events right away.
    fn search_typed(&mut self) {
        self.popup = None;
        let q = self.search.query.trim().to_string();
        self.search.running = false;
        self.search.missing.clear();
        if q.is_empty() {
            self.search.results = None;
            self.search.typed_at = None;
            self.search.last_query.clear();
            return;
        }
        self.search.results = Some(self.local_matches(&q));
        self.search.last_query = q;
        self.search.typed_at = Some(Instant::now());
    }

    fn local_matches(&self, q: &str) -> Vec<Event> {
        let ql = q.to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&ql);
        let guest = |a: &Attendee| has(&a.email) || a.name.as_deref().is_some_and(has);
        let shown: HashSet<&str> = self.calendars.iter().filter(|c| self.cal_visible(c)).map(|c| c.id.as_str()).collect();
        let mut seen = HashSet::new();
        self.buckets
            .iter()
            .filter(|((c, _), _)| shown.contains(c.as_str()))
            .flat_map(|(_, v)| v)
            // (what's found in the notes isn't something in their HTML)
            .filter(|e| has(&e.title) || has(&e.location) || (has(&e.description) && has(&strip_html(&e.description))) || e.attendees.iter().any(guest))
            .filter(|e| seen.insert(e.key()))
            .cloned()
            .collect()
    }

    /// Open tasks without a date that match a query.
    pub fn undated_matches(&self, q: &str) -> Vec<GTask> {
        let ql = q.to_lowercase();
        let shown = !ql.is_empty() && self.cal(TASKS_CAL).is_some_and(|c| self.cal_visible(c));
        self.gtasks.iter().filter(|t| shown && t.due.is_none() && !t.done && (t.title.to_lowercase().contains(&ql) || t.notes.to_lowercase().contains(&ql))).cloned().collect()
    }

    /// Tasks (from the Tasks calendar, which Google's event search doesn't cover) matching a query.
    fn task_matches(&self, q: &str) -> Vec<Event> {
        if !self.calendars.iter().any(|c| c.id == TASKS_CAL && self.cal_visible(c)) {
            return vec![];
        }
        let ql = q.to_lowercase();
        let mut seen = HashSet::new();
        self.buckets
            .iter()
            .filter(|((c, _), _)| c == TASKS_CAL)
            .flat_map(|(_, v)| v)
            .filter(|e| (e.title.to_lowercase().contains(&ql) || e.description.to_lowercase().contains(&ql)) && seen.insert(e.id.clone()))
            .cloned()
            .collect()
    }

    pub fn close_search(&mut self) {
        self.search = Search::default();
    }

    // ------------------------------------------------------------------ navigation

    /// Other days are shown: what was open about the ones before goes away.
    fn moved(&mut self) {
        self.mini = month_start(ym_of(self.cursor));
        self.popup = None;
        self.day_list = None;
        self.agenda_days = views::AGENDA_DAYS;
        self.close_search();
    }

    pub fn step(&mut self, dir: i32) {
        self.cursor = match self.settings.view {
            View::Day => self.cursor + Duration::days(dir as i64),
            View::FourDays if !self.custom_weeks() => self.days_beside(dir),
            View::FourDays => self.cursor + Duration::days(self.custom_len() * dir as i64),
            View::Week => self.cursor + Duration::days(7 * dir as i64),
            View::Month => add_months(self.cursor, dir),
            View::Year => add_months(self.cursor, 12 * dir),
            View::Schedule => self.cursor + Duration::days(30 * dir as i64),
        };
        self.moved();
    }

    fn go_today(&mut self) {
        self.scroll_to_now = true;
        self.go_to(self.today);
    }

    pub fn go_to(&mut self, d: NaiveDate) {
        self.cursor = d;
        self.moved();
    }

    fn set_view(&mut self, v: View) {
        self.close_search();
        if self.settings.view != v {
            self.settings.view = v;
            self.scroll_to_now = true;
            self.popup = None;
            self.day_list = None;
            self.save_settings();
        }
    }

    fn period_label(&self, short: bool) -> String {
        let c = self.cursor;
        let text = |d: NaiveDate, long: &str, brief: &str| d.format(if short { brief } else { long }).to_string();
        match self.settings.view {
            View::Day => text(c, "%B %-d, %Y", "%b %-d"),
            View::Month | View::Schedule => text(c, "%B %Y", "%b %Y"),
            View::Year => c.format("%Y").to_string(),
            View::Week | View::FourDays => {
                let days = self.visible_days();
                let (a, b) = (days[0], *days.last().unwrap());
                if a.month() == b.month() {
                    text(a, "%B %Y", "%b %Y")
                } else {
                    let a = if a.year() == b.year() { a.format("%b").to_string() } else { text(a, "%b %Y", "%b") };
                    format!("{a} – {}", text(b, "%b %Y", "%b"))
                }
            }
        }
    }

    fn open_search(&mut self) {
        (self.search.open, self.search.focus) = (true, true);
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.editor.is_some() || self.modal.is_some() || self.scope.is_some() || self.quick.is_some() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Z)) {
            self.popup = None;
            self.undo_last();
            return;
        }
        // the mouse's back and forward buttons go to the previous / next week, month...
        let (back, fwd) = ctx.input(|i| (i.pointer.button_pressed(egui::PointerButton::Extra1), i.pointer.button_pressed(egui::PointerButton::Extra2)));
        if back || fwd {
            self.popup = None;
            self.step(if fwd { 1 } else { -1 });
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
            self.open_search();
        }
        let pressed: Vec<Key> = ctx.input(|i| {
            if i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command {
                return vec![];
            }
            let key = |e: &egui::Event| match e {
                egui::Event::Key { key, physical_key, pressed: true, .. } => Some(shortcut(*key, *physical_key)),
                _ => None,
            };
            i.events.iter().filter_map(key).collect()
        });
        for k in pressed {
            match k {
                Key::T => self.go_today(),
                Key::D | Key::Num1 => self.set_view(View::Day),
                Key::W | Key::Num2 => self.set_view(View::Week),
                Key::M | Key::Num3 => self.set_view(View::Month),
                Key::X | Key::Num4 => self.set_view(View::FourDays),
                Key::A | Key::Num5 => self.set_view(View::Schedule),
                Key::Y | Key::Num6 => self.set_view(View::Year),
                Key::J | Key::N | Key::ArrowRight => self.step(1),
                Key::K | Key::P | Key::ArrowLeft => self.step(-1),
                Key::C => {
                    // near the top middle, unless the view shows the new event
                    let c = ctx.content_rect().center_top();
                    self.new_at_next_hour(Rect::from_min_size(pos2(c.x - 190.0, c.y + 130.0), vec2(1.0, 1.0)));
                }
                Key::R | Key::F5 => self.refresh_now(),
                Key::Slash => self.open_search(),
                Key::Questionmark => self.modal = Some(Modal::Help),
                Key::S => self.modal = Some(Modal::Settings),
                Key::L => self.open_planner(),
                Key::G => self.modal = Some(Modal::GoTo { month: month_start(ym_of(self.cursor)), text: String::new() }),
                Key::Escape => {
                    if egui::Popup::is_any_open(ctx) {
                        // (that closes itself)
                    } else if self.popup.is_some() {
                        self.popup = None;
                    } else if self.day_list.is_some() {
                        self.day_list = None;
                    } else if self.search.open {
                        self.close_search();
                    }
                }
                Key::Delete | Key::Backspace => {
                    // (not in someone else's calendar)
                    if let Some(ev) = self.popup.as_ref().and_then(|p| self.find_event(&p.key)).filter(|e| e.cal_id == TASKS_CAL || self.writable(e)) {
                        self.actions.push(Action::Delete(ev.key()));
                    }
                }
                Key::E => {
                    if let Some(ev) = self.popup.as_ref().and_then(|p| self.find_event(&p.key)) {
                        self.actions.push(Action::Edit(ev.key())); // same rules as a double-click
                    }
                }
                _ => {}
            }
        }
    }

    fn apply_actions(&mut self) {
        let popup_was_open = self.popup.as_ref().is_some_and(|p| p.opened < self.frame_nr);
        for a in std::mem::take(&mut self.actions) {
            match a {
                Action::Popup(key, anchor) => {
                    self.close_quick();
                    if let Some(ev) = self.find_event(&key) {
                        if let Some(sid) = &ev.recurring_event_id {
                            self.fetch_master((ev.cal_id.clone(), sid.clone()));
                        }
                    }
                    self.popup = Some(Popup { key, anchor, opened: self.frame_nr })
                }
                Action::Tick(key) => {
                    if let Some(TaskRef::Google { id, .. }) = task_ref(&key.1) {
                        self.toggle_task(&id);
                    }
                }
                Action::ShowDay(day, anchor) => {
                    self.popup = None;
                    self.close_quick();
                    self.day_list = Some(DayList { day, anchor, opened: self.frame_nr });
                }
                Action::New { start, end, all_day, anchor, drag } => {
                    // First click outside an open popup or a draft only closes it, like
                    // Google Calendar. Dragging out a new time always starts a new draft.
                    if popup_was_open && !drag {
                        self.popup = None;
                    } else if self.editor.is_none() && (self.quick.is_none() || drag) {
                        self.open_quick(start, end, all_day, anchor);
                    }
                    if std::mem::take(&mut self.new_as_task) {
                        if let Some(q) = &mut self.quick {
                            q.ed.task = true;
                        }
                    }
                }
                Action::GoMonth(d) => {
                    self.go_to(d);
                    self.set_view(View::Month);
                }
                Action::GoDay(d) => {
                    self.go_to(d);
                    self.set_view(View::Day);
                }
                Action::Reschedule { key, start, end, all_day } => self.request_reschedule(key, start, end, all_day),
                Action::MoveDays { key, days } => {
                    if let Some(ev) = self.find_event(&key) {
                        let s = days_later(&ev.start, days);
                        let e = if ev.all_day { days_later(&ev.end, days) } else { s + (ev.end - ev.start) };
                        self.request_reschedule(key, s, e, ev.all_day);
                    }
                }
                Action::Recolor(key, c) => self.recolor(key, c),
                Action::Duplicate(key) => {
                    if let Some(ev) = self.find_event(&key) {
                        self.open_duplicate(&ev);
                    }
                }
                Action::ToTask(key) => {
                    if let Some(ev) = self.find_event(&key) {
                        self.open_convert_to_task(&ev);
                    }
                }
                Action::Delete(key) => self.request_delete(key),
                Action::Edit(key) => {
                    // read-only calendars can't be edited (tasks always can)
                    if let Some(ev) = self.find_event(&key).filter(|e| e.cal_id == TASKS_CAL || self.writable(e)) {
                        self.open_edit(&ev);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ UI

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let (_, all) = ui.allocate_space(vec2(ui.available_width(), 36.0));
        let side = |x: Rect, l: Layout, id: &str| egui::UiBuilder::new().max_rect(x).layout(l).id_salt(id);
        let mut right = ui.new_child(side(all, Layout::right_to_left(Align::Center), "top_right"));
        self.top_right(&mut right);
        let rest = all.with_max_x(right.min_rect().left() - 8.0);
        self.top_left(&mut ui.new_child(side(rest, Layout::left_to_right(Align::Center), "top_left")));
    }

    /// The left of the top bar. In a narrow window there's less room for words.
    fn top_left(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let width = |t: &str, size: f32| ui.painter().layout_no_wrap(t.into(), font(size), pal.text).size().x;
        const NAME: &str = "Calendar";
        let room = ui.available_width() - TOP_LEFT;
        let (long, short) = (self.period_label(false), self.period_label(true));
        let fits = [(&long, 21.0), (&long, 17.0), (&short, 17.0)].into_iter().find(|(t, size)| width(t, *size) <= room);
        let named = room >= width(NAME, 21.0) + 20.0 + width(&long, 21.0);
        let title = fits.map(|(t, size)| RichText::new(t).size(size).color(pal.text));

        ui.spacing_mut().item_spacing.x = 4.0;
        if icon_button(ui, icon::MENU, "Main menu").clicked() {
            self.settings.sidebar = !self.settings.sidebar;
            self.save_settings();
        }
        ui.add_space(4.0);
        views::logo(ui, 30.0, self.today.day());
        if named {
            ui.label(RichText::new(NAME).size(21.0).color(pal.text));
            ui.add_space(16.0);
        }
        ui.add_space(12.0);
        let today_btn = Button::new(RichText::new("Today").size(14.0))
            .corner_radius(CornerRadius::same(18))
            .stroke(Stroke::new(1.0, pal.line))
            .fill(Color32::TRANSPARENT)
            .min_size(vec2(76.0, 36.0));
        if ui.add(today_btn).on_hover_text(self.today.format("%A, %B %-d (T)").to_string()).clicked() {
            self.go_today();
        }
        ui.add_space(8.0);
        if icon_button(ui, icon::LEFT, "Previous").clicked() {
            self.step(-1);
        }
        if icon_button(ui, icon::RIGHT, "Next").clicked() {
            self.step(1);
        }
        ui.add_space(8.0);
        let Some(title) = title else { return };
        if ui.add(egui::Label::new(title).sense(Sense::click())).on_hover_text("Go to date (G)").clicked() {
            self.modal = Some(Modal::GoTo { month: month_start(ym_of(self.cursor)), text: String::new() });
        }
    }

    /// The right of the top bar: search, the view, and settings (from right to left).
    fn top_right(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        ui.spacing_mut().item_spacing.x = 4.0;
        if icon_button(ui, icon::SETTINGS, "Settings (S)").clicked() {
            self.modal = Some(Modal::Settings);
        }
        if icon_button(ui, icon::HELP, "Keyboard shortcuts (?)").clicked() {
            self.modal = Some(Modal::Help);
        }
        ui.add_space(6.0);
        let view = self.settings.view;
        ComboBox::from_id_salt("view")
            .selected_text(RichText::new(self.view_label(view)).size(14.0))
            .width(118.0)
            .height(280.0)
            .show_ui(ui, |ui| {
                for v in ALL_VIEWS {
                    if ui.add(Button::selectable(v == view, self.view_label(v)).shortcut_text(v.key())).clicked() {
                        self.set_view(v); // (the same one closes the search results)
                    }
                }
            });
        ui.add_space(4.0);
        if !self.demo && icon_button(ui, icon::REFRESH, "Refresh (R)").clicked() {
            self.refresh_now();
        }
        if self.search.open {
            let width = (ui.available_width() - TOP_LEFT - 20.0).clamp(90.0, 220.0);
            let r = bidi::text_edit(ui, &mut self.search.query, font(14.0), false, "search", |t| {
                t.hint_text("Search events").desired_width(width).margin(Margin::symmetric(10, 7))
            });
            if self.search.focus {
                r.request_focus();
                self.search.focus = false;
            }
            if r.changed() {
                self.search_typed();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.popup = None;
                self.run_search();
            }
            // look in all of Google Calendar once typing pauses
            if let Some(t) = self.search.typed_at {
                let wait = StdDuration::from_millis(600);
                let age = t.elapsed();
                if age >= wait {
                    self.search.typed_at = None;
                    if self.search.query.trim().chars().count() > 1 {
                        self.run_search();
                    }
                } else {
                    ui.ctx().request_repaint_after(wait - age);
                }
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                self.close_search();
            }
        } else if icon_button(ui, icon::SEARCH, "Search (/ or Ctrl+F)").clicked() {
            self.search.open = true;
            self.search.focus = true;
        }
        let n = self.changes.count();
        if self.offline {
            let text = if n > 0 { format!("Offline · {n} to save") } else { "Offline".into() };
            let b = Button::new(RichText::new(text).size(12.5).color(pal.dim)).corner_radius(CornerRadius::same(13)).stroke(Stroke::new(1.0, pal.line)).fill(Color32::TRANSPARENT).min_size(vec2(0.0, 26.0));
            let tip = if n > 0 { "No internet connection. What you changed is saved as soon as it's back.\nClick to try now." } else { "No internet connection: these are the events from last time.\nClick to try now." };
            if ui.add(b).on_hover_text(tip).clicked() {
                self.refresh();
            }
        } else if self.busy + n > 0 || !self.pending.is_empty() {
            ui.add(egui::Spinner::new().size(16.0).color(pal.dim));
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        ui.add_space(6.0);
        let create = Button::new(RichText::new(format!("{}   Create", icon::ADD)).size(14.5).color(pal.text))
            .fill(pal.create)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(16))
            .min_size(vec2(116.0, 54.0));
        let r = ui.add(create);
        if !pal.dark {
            let rect = r.rect;
            ui.painter().rect_stroke(rect, 16, Stroke::new(1.0, theme::mix(pal.line, pal.side, 0.3)), egui::StrokeKind::Outside);
        }
        let at = r.rect;
        if r.on_hover_text("Create event (C)").clicked() {
            self.new_at_next_hour(at);
        }
        ui.add_space(8.0);
        let plan = Button::new(RichText::new(format!("{}   Plan my days", icon::CLOCK)).size(13.0).color(pal.text))
            .fill(pal.side)
            .stroke(Stroke::new(1.0, pal.line))
            .corner_radius(CornerRadius::same(14))
            .min_size(vec2(116.0, 32.0));
        if ui.add(plan).on_hover_text("Build a schedule from what you want to do (L)").clicked() {
            self.open_planner();
        }
        ui.add_space(12.0);

        let (a, b) = self.visible_range();
        let range = match self.settings.view {
            View::Week | View::Day | View::FourDays => Some((a, b)),
            _ => None,
        };
        // a dot under the days that have events
        let gs = week_start(self.mini, self.settings.week_starts_monday);
        let busy = self.day_counts(gs, gs + Duration::days(41));
        if let Some(d) = views::mini_month(ui, "side", &mut self.mini, self.cursor, self.today, self.settings.week_starts_monday, pal, range, true, Some(&busy)) {
            self.go_to(d);
        }
        ui.add_space(14.0);
        self.world_clock_ui(ui);

        egui::ScrollArea::vertical().id_salt("cals").auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(ui.available_width() - 7.0); // (the scroll bar's place)
            self.calendar_list(ui);
            self.open_tasks_ui(ui);
        });
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        egui::CentralPanel::no_frame().frame(Frame::new().fill(pal.side)).show(ui, |ui| {
            let h = ui.available_height();
            // (the steps of the setup don't fit into a small window)
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| ui.vertical_centered(|ui| {
                let steps = matches!(self.auth, AuthState::NoClient);
                ui.add_space(if steps { ((h - 660.0) / 2.0).max(16.0) } else { (h * 0.16).max(20.0) });
                views::logo(ui, 72.0, self.today.day());
                ui.add_space(12.0);
                ui.label(RichText::new("Calendar").size(30.0).color(pal.text));
                ui.label(RichText::new("A lightweight, native Google Calendar client").color(pal.dim));
                ui.add_space(28.0);

                match &self.auth {
                    AuthState::NoClient => self.setup_card(ui),
                    AuthState::SignedOut => {
                        if self.expired.is_some() {
                            ui.label(RichText::new("Your Google sign-in has expired.").color(pal.text));
                            ui.add_space(12.0);
                        }
                        let b = Button::new(RichText::new("Sign in with Google").size(15.0).color(pal.on_accent))
                            .fill(pal.accent)
                            .corner_radius(CornerRadius::same(20))
                            .min_size(vec2(220.0, 42.0));
                        if ui.add(b).clicked() {
                            self.start_sign_in();
                        }
                        ui.add_space(10.0);
                        ui.label(RichText::new("Opens your default browser. Nothing else is installed or embedded.").size(12.0).color(pal.dim));
                        let n = self.changes.count();
                        if n > 0 {
                            let what = if n == 1 { "1 change is".to_string() } else { format!("{n} changes are") };
                            ui.add_space(10.0);
                            ui.label(RichText::new(format!("{what} saved as soon as you're signed in again.")).color(pal.text));
                        }
                    }
                    AuthState::SigningIn(cancel) => {
                        let cancel = cancel.clone();
                        ui.add(egui::Spinner::new().size(28.0).color(pal.accent));
                        ui.add_space(10.0);
                        ui.label("Finish signing in in your browser…");
                        ui.add_space(10.0);
                        if ui.button("Cancel").clicked() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    AuthState::Ready => {}
                }
                ui.add_space(16.0);
            }));
        });
    }

    fn setup_card(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let dir = config::data_dir();
        Frame::new()
            .fill(pal.bg)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(1.0, pal.line))
            .inner_margin(Margin::same(24))
            .show(ui, |ui| {
                ui.set_max_width(560.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.label(RichText::new("One-time setup: connect your own Google API client").font(bold(16.0)));
                    ui.add_space(6.0);
                    ui.label(RichText::new("Google requires every desktop app to have an OAuth client. It's free and takes about 3 minutes.").color(pal.dim));
                    ui.add_space(10.0);
                    let steps = [
                        "Open Google Cloud Console and create (or pick) a project.",
                        "APIs & Services → Library → enable \"Google Calendar API\", \"Google Tasks API\" and \"Google Drive API\" (for files you attach).",
                        "OAuth consent screen → External → add your Gmail address as a test user (or publish the app so sign-ins don't expire after 7 days).",
                        "Credentials → Create credentials → OAuth client ID → Application type \"Desktop app\" → Download JSON.",
                        "Put the downloaded client_secret_….json file in the folder below, then click Continue.",
                    ];
                    for (i, s) in steps.iter().enumerate() {
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new(format!("{}.", i + 1)).font(bold(14.0)).color(pal.accent));
                            ui.add(egui::Label::new(*s).wrap());
                        });
                    }
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace().color(pal.dim)).selectable(true));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open Google Cloud Console").clicked() {
                            crate::outside::open("https://console.cloud.google.com/apis/credentials");
                        }
                        if ui.button("Open folder").clicked() {
                            crate::outside::open(&dir.to_string_lossy());
                        }
                        let b = Button::new(RichText::new("Continue").color(pal.on_accent)).fill(pal.accent);
                        if ui.add(b).clicked() {
                            self.client = config::load_client();
                            if self.client.is_some() {
                                self.auth = AuthState::SignedOut;
                            } else {
                                self.notify("No client_secret*.json found in that folder yet.".into());
                            }
                        }
                    });
                });
            });
    }

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let ctx = ui.ctx().clone();
        self.handle_keys(&ctx);
        self.look_for_wanted();

        egui::Panel::top("top")
            .frame(Frame::new().fill(pal.side).inner_margin(Margin { left: 10, right: 14, top: 8, bottom: 8 }))
            .show_separator_line(false)
            .resizable(false)
            .show(ui, |ui| self.top_bar(ui));

        // the sidebar slides in and out
        let mut sidebar = self.settings.sidebar;
        egui::Panel::left("side")
            .exact_size(SIDEBAR)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(pal.side).inner_margin(Margin { left: 14, right: 14, top: 2, bottom: 8 }))
            .show_collapsible(ui, &mut sidebar, |ui| self.sidebar(ui));
        let side_open = self.sidebar_open(&ctx);

        self.ensure_loaded();

        egui::CentralPanel::no_frame()
            .frame(Frame::new().fill(pal.side).inner_margin(Margin {
                left: ((1.0 - side_open) * 14.0).round() as i8,
                right: 14,
                top: 0,
                bottom: 14,
            }))
            .show(ui, |ui| {
                Frame::new()
                    .fill(pal.bg)
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin { left: 0, right: 6, top: 6, bottom: 6 })
                    .show(ui, |ui| {
                        ui.set_min_size(ui.available_size());
                        // slide when going to the next/previous period, fade when switching views
                        let searching = self.search.results.is_some();
                        let view = if searching { 99 } else { self.settings.view as u32 };
                        let first = match self.settings.view {
                            View::Day | View::Week | View::FourDays => self.visible_days().first().copied().unwrap_or(self.cursor),
                            View::Month => self.cursor.with_day(1).unwrap_or(self.cursor),
                            View::Year => self.cursor.with_ordinal(1).unwrap_or(self.cursor),
                            View::Schedule => self.cursor,
                        };
                        let period = if searching { 0 } else { first.num_days_from_ce() as i64 };
                        crate::anim::page(ui, "calendar", view, period, |ui| {
                            if searching {
                                self.search_view(ui);
                                return;
                            }
                            match self.settings.view {
                                View::FourDays if self.custom_weeks() => self.month_view(ui),
                                View::Day | View::Week | View::FourDays => {
                                    let days = self.visible_days();
                                    self.time_grid(ui, &days);
                                }
                                View::Month => self.month_view(ui),
                                View::Year => self.year_view(ui),
                                View::Schedule => self.schedule_view(ui),
                            }
                        });
                    });
            });

        self.day_list_ui(&ctx);
        self.apply_actions();
        self.popup_ui(&ctx);
        self.quick_ui(&ctx);
        self.editor_ui(&ctx);
        if let Some(ed) = self.editor.as_mut().filter(|e| e.want_attach) {
            ed.want_attach = false;
            self.attach_file();
        }
        self.notice_ui(&ctx);
        self.scope_ui(&ctx);
        self.modal_ui(&ctx);
        self.drops_ui(&ctx);
    }

    /// 1 when the sidebar is there, 0 when it isn't (and between them while it slides).
    fn sidebar_open(&self, ctx: &egui::Context) -> f32 {
        ctx.animate_bool_with_time(Id::unique("side_margin"), self.settings.sidebar, crate::anim::DUR)
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some(t) = &mut self.toast else { return };
        let id = Id::unique("toast");
        if !t.waits && !(t.busy && self.changes.count() > 0) {
            let life = StdDuration::from_secs(if t.undo.is_some() { 8 } else { 6 });
            // (it doesn't go away under the mouse)
            let there = ctx.memory(|m| m.area_rect(id));
            let soon = life - StdDuration::from_secs(2);
            if t.at.elapsed() > soon && ctx.pointer_hover_pos().zip(there).is_some_and(|(p, r)| r.contains(p)) {
                t.at = Instant::now() - soon;
            }
            let age = t.at.elapsed();
            if age > life {
                self.toast = None;
                return;
            }
            ctx.request_repaint_after(life - age);
        }
        let msg = t.msg.clone();
        // (no Undo of a change while something else is being changed that may need it)
        let reopens = matches!(self.undos.last(), Some((Undo::Discard(..), _)));
        let undo = t.undo.filter(|_| self.scope.is_none() && (self.editor.is_none() || reopens));
        let mut close = false;
        let mut do_undo = false;
        // beside the sidebar: there are tasks to tick at its end
        let side = if matches!(self.auth, AuthState::Ready) { SIDEBAR * self.sidebar_open(ctx) } else { 0.0 };
        // (the planner has its buttons down there)
        let (place, off) = if matches!(self.modal, Some(Modal::Planner)) { (Align2::CENTER_TOP, vec2(0.0, 28.0)) } else { (Align2::LEFT_BOTTOM, vec2(side + 24.0, -24.0)) };
        let shown = egui::Area::new(id)
            .anchor(place, off)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(0x30, 0x30, 0x30))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let room = (ctx.content_rect().width() - 100.0).min(480.0) - undo.map_or(30.0, |_| 100.0);
                            bidi::label(ui, &msg, font(14.0), Color32::from_rgb(0xf2, 0xf2, 0xf2), room, 4);
                            if let Some(label) = undo {
                                ui.add_space(12.0);
                                let b = Button::new(RichText::new(label).font(bold(14.0)).color(Color32::from_rgb(0xa8, 0xc7, 0xfa))).frame(false);
                                if ui.add(b).on_hover_text("Ctrl+Z").clicked() {
                                    do_undo = true;
                                }
                            }
                            if ui.add(Button::new(RichText::new(icon::CLOSE).size(11.0).color(Color32::LIGHT_GRAY)).frame(false)).clicked() {
                                close = true;
                            }
                        });
                    });
            });
        crate::anim::pop(ctx, "toast", shown.response.layer_id, shown.response.rect, 14.0);
        if do_undo {
            self.undo_last();
        } else if close {
            self.toast = None;
        }
    }

    fn popup_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = self.popup.take() else { return };
        let Some(ev) = self.find_event(&p.key) else { return };
        if ev.cal_id == TASKS_CAL {
            return self.task_popup(ctx, p, ev);
        }
        let list_open = egui::Popup::is_any_open(ctx); // (Esc closes that first)
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let writable = self.writable(&ev);
        let color = self.ev_color(&ev);
        let cal = self.cal(&ev.cal_id).cloned().unwrap_or_default();
        let rule = ev.recurring_event_id.as_ref().and_then(|s| self.masters.get(&(ev.cal_id.clone(), s.clone()))).and_then(edits::rule_here);
        let asked = ev.self_status().filter(|_| !ev.attendees.iter().any(|a| a.is_self && a.organizer));

        let w = 410.0;
        let screen = ctx.content_rect();
        let mut keep = true;
        let mut edit = false;
        let mut delete = false;
        let mut rsvp: Option<&'static str> = None;

        let id = Id::unique("event_popup");
        let resp = egui::Window::new("event")
            .id(id)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(card_pos(ctx, id, p.anchor, w + 28.0, 380.0))
            .min_height(screen.height() - 20.0) // (it's as high as what's in it; this is how high it may be)
            .constrain(true)
            .frame(
                Frame::popup(&ctx.global_style())
                    .fill(pal.bg)
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin { left: 10, right: 16, top: 8, bottom: 18 }),
            )
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.allocate_ui_with_layout(vec2(w, 36.0), Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::CLOSE, "Close").clicked() {
                        keep = false;
                    }
                    let (more, _) = egui::containers::menu::MenuButton::from_button(icon_only(icon::MORE)).ui(ui, |ui| self.event_menu(ui, &ev));
                    more.on_hover_text("Options");
                    if !ev.birthday() && icon_button(ui, icon::TASK, "Convert to task").clicked() {
                        self.actions.push(Action::ToTask(ev.key()));
                    }
                    if writable {
                        let what = if ev.birthday() { "birthday" } else { "event" };
                        if icon_button(ui, icon::DELETE, &format!("Delete {what} (Del)")).clicked() {
                            delete = true;
                        }
                        if icon_button(ui, icon::EDIT, &format!("Edit {what} (E)")).clicked() {
                            edit = true;
                        }
                    }
                });
                let row = |ui: &mut egui::Ui, ic: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
                    ui.horizontal_top(|ui| {
                        ui.add_sized([40.0, 20.0], egui::Label::new(RichText::new(ic).size(16.0).color(pal.dim)));
                        ui.vertical(|ui| add(ui));
                    });
                    ui.add_space(6.0);
                };

                let most = screen.height() - if asked.is_some() { 140.0 } else { 90.0 };
                egui::ScrollArea::vertical().max_height(most.max(160.0)).show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(40.0, 28.0), Sense::hover());
                        if ev.birthday() {
                            theme::icon_in(ui.painter(), r.center(), icon::CAKE, 20.0, color);
                        } else {
                            ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(16.0, 16.0)), 4, color);
                        }
                        ui.vertical(|ui| {
                            let fmt = if ev.declined() { struck(font(21.0), pal.text) } else { TextFormat::simple(font(21.0), pal.text) };
                            bidi_text_fmt(ui, &ev.title_or_default(), fmt, 4);
                            ui.label(RichText::new(describe_when(&ev, h24)).color(pal.dim));
                            if ev.recurring() {
                                // (a birthday on February 29 is on the last day of February)
                                let txt = match &rule {
                                    Some(r) if !ev.birthday() || r.bymonthday.is_some() => r.describe(ev.start_date()),
                                    _ if ev.birthday() => "Every year".into(),
                                    _ => "Recurring event".into(),
                                };
                                ui.label(RichText::new(format!("{}  {txt}", icon::REPEAT)).size(12.5).color(pal.dim));
                            }
                        });
                    });
                    ui.add_space(10.0);

                    if let Some(m) = &ev.meet {
                        row(ui, icon::VIDEO, &mut |ui| {
                            let b = Button::new(RichText::new("Join with Google Meet").color(pal.on_accent))
                                .fill(pal.accent)
                                .corner_radius(CornerRadius::same(18));
                            if ui.add(b).clicked() {
                                let _ = open_web(m);
                            }
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(m.trim_start_matches("https://")).size(12.0).color(pal.dim));
                                if ui.add(Button::new(RichText::new(icon::COPY).size(11.0).color(pal.dim)).frame(false)).on_hover_text("Copy the link").clicked() {
                                    ui.ctx().copy_text(m.clone());
                                    self.notify("Link copied".into());
                                }
                            });
                        });
                    }
                    if !ev.location.is_empty() {
                        row(ui, icon::PIN, &mut |ui| {
                            let r = bidi_text(ui, &ev.location, font(14.0), pal.accent, 3);
                            let resp = ui.interact(r, Id::unique(("loc", &ev.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                            let link = is_web_link(&ev.location);
                            if resp.on_hover_text(if link { "Open" } else { "Open in Maps" }).clicked() {
                                let url = if link { ev.location.clone() } else { format!("https://www.google.com/maps/search/?api=1&query={}", auth::enc(&ev.location)) };
                                let _ = open_web(&url);
                            }
                        });
                    }
                    if !ev.attendees.is_empty() {
                        row(ui, icon::PEOPLE, &mut |ui| self.popup_guests(ui, &ev));
                    }
                    let desc = strip_html(&ev.description);
                    if !desc.is_empty() {
                        row(ui, icon::TEXT, &mut |ui| {
                            egui::ScrollArea::vertical().id_salt("notes").max_height((screen.height() - 440.0).max(200.0)).show(ui, |ui| {
                                bidi_text(ui, &desc, font(13.5), pal.text, usize::MAX);
                            });
                            links_ui(ui, &ev.description); // (the text may hide them)
                        });
                    }
                    if !ev.attachments.is_empty() {
                        row(ui, icon::ATTACH, &mut |ui| {
                            for a in &ev.attachments {
                                if ui.link(bidi::one_line(ui, &bidi::file_name(&a.title), w - 60.0)).on_hover_text(&a.url).clicked() && !a.url.is_empty() {
                                    let _ = open_web(&a.url);
                                }
                            }
                        });
                    }
                    let rems: Vec<Reminder> = if ev.use_default_reminders {
                        if ev.all_day { vec![] } else { cal.default_reminders.clone() }
                    } else {
                        ev.reminders.clone()
                    };
                    if !rems.is_empty() || ev.notify_end {
                        row(ui, icon::BELL, &mut |ui| {
                            for r in &rems {
                                ui.label(describe_reminder(r, ev.all_day, h24));
                            }
                            if ev.notify_end {
                                ui.label("Notification at end");
                            }
                        });
                    }
                    if let Some(l) = ev.color_id.as_ref().and_then(|c| self.settings.labels.iter().find(|l| &l.color == c)) {
                        row(ui, icon::TAG, &mut |ui| {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::hover());
                                ui.painter().circle_filled(r.center(), 6.0, color);
                                bidi_text(ui, &l.name, font(14.0), pal.text, 1);
                            });
                        });
                    }
                    row(ui, icon::CALENDAR, &mut |ui| {
                        bidi_text(ui, &cal.name, font(14.0), pal.text, 1);
                        if ev.birthday() {
                            if let Some((text, page)) = birthdays::source(&ev)
                                && ui.link(RichText::new(text).size(12.0)).clicked()
                            {
                                let _ = open_web(&page);
                            }
                            return; // (they're all private, and take no time)
                        }
                        if let Some(o) = &ev.organizer {
                            if o != &cal.name && o != &cal.id {
                                bidi_text(ui, &format!("Created by: {o}"), font(12.0), pal.dim, 1);
                            }
                        }
                        let mut extra = vec![];
                        if ev.transparent {
                            extra.push("Free");
                        }
                        match ev.visibility.as_str() {
                            "private" => extra.push("Private"),
                            "public" => extra.push("Public"),
                            _ => {}
                        }
                        if !extra.is_empty() {
                            ui.label(RichText::new(extra.join(" · ")).size(12.0).color(pal.dim));
                        }
                    });
                });

                if let Some(status) = asked {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label("Going?");
                        ui.add_space(8.0);
                        for (label, val) in [("Yes", "accepted"), ("No", "declined"), ("Maybe", "tentative")] {
                            let sel = status == val;
                            let b = Button::new(RichText::new(label).color(if sel { pal.on_accent } else { pal.text }))
                                .fill(if sel { pal.accent } else { Color32::TRANSPARENT })
                                .stroke(Stroke::new(1.0, pal.line))
                                .corner_radius(CornerRadius::same(16));
                            if ui.add(b).clicked() && !sel {
                                rsvp = Some(val);
                            }
                        }
                    });
                }
            });

        if let Some(r) = &resp {
            crate::anim::pop(ctx, "event_popup", r.response.layer_id, r.response.rect, 6.0);
            if p.opened == self.frame_nr {
                ctx.move_to_top(r.response.layer_id); // (above the list it was opened from)
            }
            if p.opened != self.frame_nr && r.response.clicked_elsewhere() && self.editor.is_none() && !list_open {
                keep = false;
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) && !list_open {
            keep = false;
        }
        if let Some(s) = rsvp {
            self.rsvp(p.key.clone(), s);
            keep &= self.scope.is_none();
        }
        if delete {
            return self.request_delete(p.key);
        }
        if edit {
            return self.open_edit(&ev);
        }
        // an action from the ⋮ menu (edit/duplicate/delete) closes the popup
        if self.actions.iter().any(|a| matches!(a, Action::Edit(_) | Action::Duplicate(_) | Action::ToTask(_) | Action::Delete(_))) {
            keep = false;
            self.apply_actions();
        }
        if keep && self.editor.is_none() {
            self.popup = Some(p);
        }
    }

    /// The guests in an event's popup: what they answered, and who they are.
    fn popup_guests(&mut self, ui: &mut egui::Ui, ev: &Event) {
        let pal = self.pal;
        let summary = guest_summary(&ev.attendees);
        let (n, answers) = summary.split_once(" · ").unwrap_or((&summary, ""));
        ui.label(n);
        if !answers.is_empty() {
            ui.label(RichText::new(answers).size(12.0).color(pal.dim));
        }
        if !ev.guests_can_see && !ev.self_organizer {
            return;
        }
        ui.spacing_mut().interact_size.y = 18.0; // (as close together as other lines)
        const SHOW: usize = 12;
        let key = Id::unique(("all_guests", &ev.id));
        let all = ev.attendees.len() <= SHOW || ui.data(|d| d.get_temp(key).unwrap_or(false));
        for a in ev.attendees.iter().take(if all { usize::MAX } else { SHOW - 2 }) {
            let (mark, c) = match a.status.as_str() {
                "accepted" => (icon::CHECK, Color32::from_rgb(0x1e, 0x8e, 0x3e)),
                "declined" => (icon::CLOSE, pal.danger),
                "tentative" => (icon::HELP, pal.dim),
                _ => ("  ", pal.dim),
            };
            ui.horizontal(|ui| {
                ui.add_sized([14.0, 18.0], egui::Label::new(RichText::new(mark).size(11.0).color(c)));
                let mut name = bidi::isolate(a.name.as_ref().unwrap_or(&a.email));
                if a.organizer {
                    name.push_str("  · Organizer");
                }
                if a.optional {
                    name.push_str("  · Optional");
                }
                let r = bidi_text(ui, &name, font(13.0), pal.text, 1);
                ui.interact(r, key.with(&a.email), Sense::hover()).on_hover_text(&a.email);
            });
        }
        if !all && ui.link(RichText::new(format!("Show all {}", ev.attendees.len())).size(12.5)).clicked() {
            ui.data_mut(|d| d.insert_temp(key, true));
        }
        // like Google's "Email guests": a new mail to everyone else, about this event
        if let Some((url, who)) = mail_to_guests(ev) {
            if ui.link(RichText::new("✉  Email guests").size(12.5)).on_hover_text("Write to the guests in your mail app").clicked() {
                if url.len() > 2000 {
                    // (longer links don't arrive)
                    ui.ctx().copy_text(who);
                    self.notify("Too many guests for one link. Their addresses are copied, so you can paste them.".into());
                } else if !crate::outside::open(&url) {
                    self.notify("Couldn't open a mail app.".into());
                }
            }
        }
    }

    fn scope_ui(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.scope.take() else {
            self.scope_shown = false;
            return;
        };
        // the Enter or Esc that opened the dialog must not also answer it
        let keys = std::mem::replace(&mut self.scope_shown, true);
        let task = d.ev.cal_id == TASKS_CAL;
        let deleting = if task { d.task.is_none() } else { d.edit == Edit::Delete };
        let answering = matches!(&d.edit, Edit::Change(c) if c.answer.is_some());
        let pal = self.pal;
        let (mut cancel, mut ok) = (false, false);
        let title = match (deleting, task) {
            (true, _) if d.ev.birthday() => "Delete this birthday?",
            (true, _) if d.allow.len() == 1 => "Delete this event?",
            (true, true) => "Delete repeating task",
            (true, false) => "Delete repeating event",
            _ if answering => "Answer for a repeating event",
            (false, true) => "Change repeating task",
            (false, false) => "Edit repeating event",
        };
        let mine = d.ev.self_organizer || d.ev.guests_can_modify;
        let note = match (deleting, mine) {
            _ if d.ev.birthday() && d.ev.contact.is_some() => "It's gone from every year then. (Google Contacts still has it.)",
            _ if d.ev.birthday() => "It's gone from every year then.",
            _ if task || answering || !has_guests(&d.ev) => "",
            (true, true) => "The guests get an email that it's cancelled.",
            (true, false) => "The organizer sees that you're not coming.",
            (false, true) => "The guests get an email about the change.",
            (false, false) => "You're a guest: what you change is only for you.",
        };
        let shown = egui::Modal::new(Id::unique("scope"))
            .frame(Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(18)).inner_margin(Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(RichText::new(title).size(20.0));
                bidi_text(ui, &d.ev.title_or_default(), font(13.5), pal.dim, 1);
                ui.add_space(10.0);
                if d.allow.len() > 1 {
                    for s in d.allow {
                        let text = match (s, task) {
                            (Scope::This, true) => "Only this task",
                            (Scope::This, false) => "Only this event",
                            (Scope::Following, true) => "This task and future ones",
                            (Scope::Following, false) => "This event and future events",
                            (Scope::All, true) => "All of them",
                            (Scope::All, false) => "All events",
                        };
                        crate::theme::radio_value(ui, &mut d.choice, *s, text);
                    }
                }
                if !note.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(note).size(12.5).color(pal.dim));
                }
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                    let b = Button::new(RichText::new(if deleting { "Delete" } else { "OK" }).color(if deleting { Color32::WHITE } else { pal.on_accent })).fill(if deleting { pal.danger } else { pal.accent }).corner_radius(CornerRadius::same(18)).min_size(vec2(72.0, 34.0));
                    ok |= ui.add(b).on_hover_text("Enter").clicked();
                    cancel |= ui.add(Button::new("Cancel").frame(false).min_size(vec2(72.0, 34.0))).clicked();
                });
            });
        crate::anim::pop(ctx, "scope", shown.response.layer_id, shown.response.rect, 10.0);
        if keys {
            cancel |= shown.backdrop_response.clicked() || ctx.input(|i| i.key_pressed(Key::Escape));
            ok |= ctx.input(|i| i.key_pressed(Key::Enter));
        }
        if ok {
            let s = d.choice;
            self.run_scoped(d, s);
        } else if !cancel {
            self.scope = Some(d);
        } else if let Some(mut ed) = d.draft {
            ed.first_frame = true;
            self.editor = Some(*ed); // (back to where it was typed)
        }
    }

    fn modal_ui(&mut self, ctx: &egui::Context) {
        let Some(mut m) = self.modal.take() else { return };
        let pal = self.pal;
        let mut keep = true;
        let frame = Frame::popup(&ctx.global_style()).corner_radius(CornerRadius::same(18));
        let frame = match m {
            Modal::Planner => frame.fill(pal.side).inner_margin(Margin::ZERO), // (does its own layout)
            _ => frame.fill(pal.bg).inner_margin(Margin::same(24)),
        };
        let resp = egui::Modal::new(Id::unique("modal")).frame(frame).show(ctx, |ui| match &mut m {
            Modal::Settings => self.settings_ui(ui, &mut keep),
            Modal::Planner => self.planner_ui(ui, &mut keep),
            Modal::Import { name, items, skipped, cal } => self.import_ui(ui, name, items, *skipped, cal, &mut keep),
            Modal::Holidays => self.holidays_ui(ui, &mut keep),
            Modal::Labels => {
                ui.set_width(380.0);
                ui.label(RichText::new("Event labels").size(20.0));
                ui.label(RichText::new("Name your event colors. Labels appear in the color menu (right-click an event) and in the editor.").size(12.0).color(pal.dim));
                ui.add_space(8.0);
                let mut remove = None;
                let added = Id::unique("label_added");
                let room = (ctx.content_rect().height() - 230.0).max(120.0);
                egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                    for (i, l) in self.settings.labels.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            let c = event_color(&l.color).unwrap_or(pal.accent);
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 7.0, c);
                            let cname = EVENT_COLORS.iter().find(|x| x.0 == l.color).map(|x| x.1).unwrap_or("?");
                            ComboBox::from_id_salt(("lblc", i)).selected_text(cname).width(100.0).show_ui(ui, |ui| {
                                for (id, name, col) in EVENT_COLORS {
                                    ui.horizontal(|ui| {
                                        let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                        ui.painter().circle_filled(r.center(), 6.0, rgb(col));
                                        ui.selectable_value(&mut l.color, id.to_string(), name);
                                    });
                                }
                            });
                            let r = bidi::text_edit(ui, &mut l.name, font(14.0), false, &format!("lbl{i}"), |t| t.desired_width(170.0).hint_text("Label name"));
                            if ctx.data(|d| d.get_temp(added)) == Some(i) {
                                ctx.data_mut(|d| d.remove_temp::<usize>(added));
                                r.request_focus();
                                r.scroll_to_me(None);
                            }
                            if small_icon(ui, icon::DELETE, "Remove label").clicked() {
                                remove = Some(i);
                            }
                        });
                    }
                });
                if let Some(i) = remove {
                    self.settings.labels.remove(i);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Add label", icon::ADD)).clicked() {
                        let used: Vec<String> = self.settings.labels.iter().map(|l| l.color.clone()).collect();
                        let color = EVENT_COLORS.iter().map(|c| c.0.to_string()).find(|c| !used.contains(c)).unwrap_or_else(|| "1".into());
                        ctx.data_mut(|d| d.insert_temp(added, self.settings.labels.len())); // (its name is typed next)
                        self.settings.labels.push(crate::config::Label { name: String::new(), color });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Done").clicked() {
                            keep = false;
                        }
                    });
                });
            }
            Modal::Help => {
                ui.set_width(460.0);
                ui.label(RichText::new("Keyboard shortcuts").size(20.0));
                ui.add_space(8.0);
                let rows = [
                    ("T", "Go to today"),
                    ("J / N / →", "Next period"),
                    ("K / P / ←", "Previous period"),
                    ("D  W  M  X  A  Y", "Day, week, month, custom, schedule, year (or 1 to 6)"),
                    ("G", "Go to date"),
                    ("C", "Create event"),
                    ("E", "Edit the open event"),
                    ("Delete / Backspace", "Delete the open event"),
                    ("/  or  Ctrl+F", "Search"),
                    ("R  or  F5", "Refresh"),
                    ("S", "Settings"),
                    ("L", "Plan my days"),
                    ("?", "This list"),
                    ("Ctrl+Z", "Undo the last change"),
                    ("Ctrl+scroll", "Zoom the hours (day and week)"),
                    ("Mouse back / forward", "Previous / next period"),
                    ("Scroll", "Next or previous month (month view)"),
                    ("Esc", "Close"),
                    ("Ctrl+Enter", "Save in the editor, or add the plan"),
                    ("S / Ctrl+Z / Ctrl+Y", "Shuffle, undo, redo (Plan my days)"),
                ];
                let room = (ctx.content_rect().height() - 260.0).max(160.0);
                egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                    egui::Grid::new("keys").spacing(vec2(24.0, 4.0)).min_row_height(22.0).show(ui, |ui| {
                        for (k, d) in rows {
                            ui.label(RichText::new(k).font(bold(13.0)));
                            ui.label(d);
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Mouse: drag on the grid to create, drag events to move them, drag their top or bottom edge to stretch them, right-click an empty time to add an event or task there, right-click events and calendars for more.").size(12.0).color(pal.dim));
                ui.add_space(8.0);
                if ui.button("Close").clicked() {
                    keep = false;
                }
            }
            Modal::GoTo { month, text } => {
                ui.set_width(260.0);
                ui.label(RichText::new("Go to date").size(20.0));
                ui.add_space(6.0);
                let r = bidi::text_edit(ui, text, font(15.0), false, "goto", |t| t.hint_text("25/12, monday, +3 weeks").desired_width(f32::INFINITY).margin(Margin::symmetric(10, 7)));
                r.request_focus();
                let day = inputs::read_day(text, self.today);
                if let Some(d) = day.filter(|_| r.changed()) {
                    *month = month_start(ym_of(d));
                }
                let (said, color) = match day {
                    Some(d) => (long_day(d), pal.text),
                    None if text.trim().is_empty() => ("Type a date, or choose one".into(), pal.dim),
                    None => ("Which day is that?".into(), pal.dim),
                };
                ui.label(RichText::new(said).size(13.0).color(color));
                ui.add_space(6.0);
                let clicked = views::mini_month(ui, "goto", month, day.unwrap_or(self.cursor), self.today, self.settings.week_starts_monday, pal, None, true, None);
                if let Some(d) = clicked.or(day.filter(|_| ui.input(|i| i.key_pressed(Key::Enter)))) {
                    self.go_to(d);
                    keep = false;
                }
            }
            Modal::Calendar(ask) => self.calendar_dialog(ui, ask, &mut keep),
        });
        crate::anim::pop(ctx, "modal", resp.response.layer_id, resp.response.rect, 10.0);
        // (Esc or a click outside closes an open dropdown first)
        if !resp.any_popup_open && (resp.should_close() || ctx.input(|i| i.key_pressed(Key::Escape))) {
            keep = false;
        }
        match (&m, &self.planner) {
            _ if keep => {}
            (Modal::Planner, Some(p)) => p.cfg.save(),
            (Modal::Labels, _) => {
                self.settings.labels.retain(|l| !l.name.trim().is_empty());
                self.save_settings();
            }
            _ => {}
        }
        if keep {
            self.modal = Some(m);
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, keep: &mut bool) {
        let pal = self.pal;
        let every = |s: &Settings| (s.notify_every_start, s.notify_every_end);
        let before = every(&self.settings);
        let mut changed = false;
        let mut sign_out = false;
        ui.set_width(520.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Settings").size(22.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::CLOSE, "Close").clicked() {
                    *keep = false;
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (t, label) in [(SettingsTab::General, "General"), (SettingsTab::Notifications, "Notifications"), (SettingsTab::Account, "Account")] {
                let sel = self.settings_tab == t;
                let b = Button::new(RichText::new(label).size(13.0).color(if sel { pal.on_accent } else { pal.text }))
                    .fill(if sel { pal.accent } else { Color32::TRANSPARENT })
                    .stroke(Stroke::new(1.0, if sel { pal.accent } else { pal.line }))
                    .corner_radius(CornerRadius::same(15))
                    .min_size(vec2(84.0, 30.0));
                if ui.add(b).clicked() {
                    self.settings_tab = t;
                }
            }
        });
        ui.add_space(2.0);
        let tab = self.settings_tab;
        // the same height on every tab, so the dialog doesn't jump
        let h = (ui.ctx().content_rect().height() - 210.0).clamp(200.0, 560.0);
        egui::ScrollArea::vertical().id_salt(("settings", tab as u8)).max_height(h).min_scrolled_height(h).auto_shrink([false, false]).show(ui, |ui| {
            let section = |ui: &mut egui::Ui, t: &str| {
                ui.add_space(10.0);
                ui.label(RichText::new(t).font(bold(15.0)).color(pal.accent));
                ui.add_space(2.0);
            };

            if tab == SettingsTab::Notifications {
                ui.add_space(10.0);
                let mut on = self.settings.notifications;
                if crate::theme::check(ui, &mut on, "Desktop notifications for event reminders").changed() {
                    self.settings.notifications = on;
                    self.save_settings();
                    if !self.demo {
                        std::thread::spawn(move || notify::apply(on));
                    }
                }
                let unchecked = match widget::Saved::load().on {
                    true => "When this is unchecked, it only stays for the today widget.",
                    false => "Uncheck to turn it off and remove it from startup.",
                };
                let about = "Arrive even when this window is closed: a tiny background helper (a few MB of RAM) runs in the tray and starts with Windows.";
                ui.label(RichText::new(format!("{about} {unchecked}")).size(12.0).color(pal.dim));
                ui.add_enabled_ui(self.settings.notifications, |ui| {
                    changed |= self.notification_look_ui(ui);
                });
                if !self.demo {
                    let running = notify::agent_running();
                    ui.label(
                        RichText::new(if running { "● Background helper is running" } else { "○ Background helper is not running" })
                            .size(12.0)
                            .color(if running { Color32::from_rgb(0x1e, 0x8e, 0x3e) } else { pal.dim }),
                    );
                    ui.ctx().request_repaint_after(StdDuration::from_secs(1));
                }
            }

            if tab == SettingsTab::General {
                section(ui, "View options");
                changed |= crate::theme::check(ui, &mut self.settings.show_weekends, "Show weekends").changed();
                changed |= crate::theme::check(ui, &mut self.settings.show_declined, "Show declined events").changed();
                changed |= crate::theme::check(ui, &mut self.settings.week_numbers, "Show week numbers").changed();
                changed |= crate::theme::check(ui, &mut self.settings.week_starts_monday, "Start week on Monday").changed();
                changed |= crate::theme::check(ui, &mut self.settings.use_24h, "24-hour time").changed();
                ui.horizontal(|ui| {
                    ui.label("Default event duration");
                    let mut d = self.settings.default_duration;
                    ComboBox::from_id_salt("dur").selected_text(fmt_duration(d as i64)).show_ui(ui, |ui| {
                        for m in [15, 30, 45, 60, 90, 120] {
                            ui.selectable_value(&mut d, m, fmt_duration(m as i64));
                        }
                    });
                    if d != self.settings.default_duration {
                        self.settings.default_duration = d;
                        changed = true;
                    }
                });
                changed |= crate::theme::check(ui, &mut self.settings.speedy, "Speedy meetings")
                    .on_hover_text("New events end early: 5 minutes for events up to 30 minutes, 10 minutes for longer ones")
                    .changed();
                ui.horizontal(|ui| {
                    ui.label("Custom view");
                    let mut d = self.settings.custom_days;
                    ComboBox::from_id_salt("custom_view").selected_text(config::custom_label(d)).show_ui(ui, |ui| {
                        for n in config::CUSTOM_LENGTHS {
                            ui.selectable_value(&mut d, n, config::custom_label(n));
                        }
                    });
                    if d != self.settings.custom_days {
                        self.settings.custom_days = d;
                        changed = true;
                    }
                    ui.label(RichText::new("(the X view)").size(12.0).color(pal.dim));
                });
                ui.horizontal(|ui| {
                    ui.label("Hour height");
                    changed |= ui.add(egui::Slider::new(&mut self.settings.hour_height, 32.0..=120.0).show_value(false)).on_hover_text("Also: hold Ctrl and scroll in the day or week view").changed();
                });

                if !self.demo {
                    section(ui, "Today widget");
                    let mut on = widget::Saved::load().on;
                    if crate::theme::check(ui, &mut on, "Show today's events in a small window on the desktop").changed() {
                        widget::Saved::switch(on);
                        let n = self.settings.notifications;
                        std::thread::spawn(move || {
                            notify::tell_agent();
                            notify::apply(n);
                        });
                    }
                    ui.label(RichText::new("Drag it to any place. Its pin keeps it on top of other windows, and a right-click on it has more.").size(12.0).color(pal.dim));
                }

                section(ui, "Time zones");
                changed |= self.time_zone_settings(ui);

                section(ui, "Alternate calendar");
                ui.horizontal(|ui| {
                    ui.label("Also show dates from");
                    let mut a = self.settings.alt_calendar;
                    ComboBox::from_id_salt("alt_cal").selected_text(a.label()).width(230.0).show_ui(ui, |ui| {
                        for v in [config::AltCalendar::Off, config::AltCalendar::Hebrew, config::AltCalendar::HebrewLatin] {
                            ui.selectable_value(&mut a, v, v.label());
                        }
                    });
                    if a != self.settings.alt_calendar {
                        self.settings.alt_calendar = a;
                        changed = true;
                    }
                });

                section(ui, "Theme");
                let before = self.settings.theme;
                ui.horizontal(|ui| {
                    crate::theme::radio_value(ui, &mut self.settings.theme, ThemePref::System, "Device default");
                    crate::theme::radio_value(ui, &mut self.settings.theme, ThemePref::Light, "Light");
                    crate::theme::radio_value(ui, &mut self.settings.theme, ThemePref::Dark, "Dark");
                });
                if before != self.settings.theme {
                    apply_theme(ui.ctx(), self.settings.theme);
                    changed = true;
                }
            }

            if tab == SettingsTab::Account {
                ui.add_space(10.0);
                if let Some(c) = self.calendars.iter().find(|c| c.primary) {
                    ui.label(RichText::new(&c.id).color(pal.dim));
                    if let Some(tz) = &c.time_zone {
                        ui.label(RichText::new(format!("Time zone: {tz}")).size(12.0).color(pal.dim));
                    }
                }
                if !self.demo && ui.button("Sign out").clicked() {
                    sign_out = true;
                }
                section(ui, "Import");
                ui.label(RichText::new("Add the events in an .ics file (from Outlook, Apple Calendar or another Google account) to one of your calendars.").size(12.0).color(pal.dim));
                ui.horizontal(|ui| {
                    if ui.button("Import events from a file").clicked() {
                        self.start_import();
                    }
                    if ui.button("Browse holiday calendars").clicked() {
                        self.modal = Some(Modal::Holidays);
                        *keep = false;
                    }
                });
                ui.add_space(4.0);
                ui.label(RichText::new(format!("Data folder: {}", config::data_dir().display())).size(11.0).color(pal.dim));
            }
        });
        if changed {
            self.save_settings();
            if every(&self.settings) != before && !self.demo {
                notify::poke_agent();
            }
        }
        if sign_out {
            *keep = false;
            self.sign_out();
        }
    }
}

/// It's one of that series' occurrences, from `from` on.
fn in_series(e: &Event, sid: &str, from: Option<DateTime<Local>>) -> bool {
    e.recurring_event_id.as_deref() == Some(sid) && from.is_none_or(|f| e.orig_start.unwrap_or(e.start) >= f)
}

pub fn apply_theme(ctx: &egui::Context, t: ThemePref) {
    ctx.set_theme(match t {
        ThemePref::System => egui::ThemePreference::System,
        ThemePref::Light => egui::ThemePreference::Light,
        ThemePref::Dark => egui::ThemePreference::Dark,
    });
}

/// A link that starts a mail to an event's other guests, and their addresses. Whatever is in an
/// invitation comes from someone else, so all of it is escaped (or it could add fields).
pub fn mail_to_guests(ev: &Event) -> Option<(String, String)> {
    let who: Vec<&str> = ev.attendees.iter().filter(|a| !a.is_self && a.email.contains('@') && !a.email.ends_with("calendar.google.com")).map(|a| a.email.as_str()).collect();
    let to: Vec<String> = who.iter().map(|a| url_escape(a).replace("%40", "@")).collect();
    (!who.is_empty()).then(|| (format!("mailto:{}?subject={}", to.join(","), url_escape(&ev.title_or_default())), who.join(", ")))
}

/// Percent-encodes text for a mailto: link.
fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn icon_only(ic: &str) -> Button<'static> {
    Button::new(RichText::new(ic).size(15.0)).frame(false).corner_radius(CornerRadius::same(18)).min_size(vec2(36.0, 36.0))
}

pub fn icon_button(ui: &mut egui::Ui, ic: &str, tip: &str) -> egui::Response {
    ui.add(icon_only(ic)).on_hover_text(tip)
}

/// A smaller one, for the end of a line.
pub fn small_icon(ui: &mut egui::Ui, ic: &str, tip: &str) -> egui::Response {
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = vec2(4.0, 2.0);
        let color = ui.visuals().weak_text_color();
        ui.add(Button::new(RichText::new(ic).size(11.5).color(color)).frame(false).corner_radius(CornerRadius::same(14)).min_size(vec2(28.0, 28.0)))
    })
    .inner
    .on_hover_text(tip)
}

/// Bidi-correct wrapped text. It takes the full available width, but stands at its left, beside its
/// icon or mark, whatever its language (lines that are read from the right end at the same place).
/// Gives back where the text itself is.
pub fn bidi_text(ui: &mut egui::Ui, text: &str, f: FontId, color: Color32, max_rows: usize) -> Rect {
    bidi_text_fmt(ui, text, TextFormat::simple(f, color), max_rows)
}

pub fn bidi_text_fmt(ui: &mut egui::Ui, text: &str, fmt: TextFormat, max_rows: usize) -> Rect {
    let (w, color) = (ui.available_width().max(20.0), fmt.color);
    let g = ui.painter().layout_job(bidi::job(ui.painter(), text, fmt, w, max_rows));
    let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y), Sense::hover());
    let shown = r.with_max_x(r.left() + g.size().x);
    ui.painter().galley(pos2(bidi::left_x(&g, r.left()), r.top()), g, color);
    shown
}

/// Text with a line through it: a task that's done, an event you declined.
pub fn struck(f: FontId, color: Color32) -> TextFormat {
    TextFormat { strikethrough: Stroke::new((f.size / 14.0).max(1.0), color), ..TextFormat::simple(f, color) }
}

/// The links in a text, to click.
pub fn links_ui(ui: &mut egui::Ui, text: &str) {
    for l in find_links(text) {
        let shown = l.trim_start_matches("https://").trim_start_matches("http://");
        let shown = if shown.chars().count() > 48 { format!("{}…", shown.chars().take(47).collect::<String>()) } else { shown.to_string() };
        if ui.link(RichText::new(format!("{}  {shown}", icon::OPEN)).size(12.5)).on_hover_text(&l).clicked() {
            let _ = open_web(&l);
        }
    }
}

/// Where the card `id` goes: beside `anchor`, and as far up as it has to be. It's `w` wide and as
/// high as in the last frame, or about `h`.
pub fn card_pos(ctx: &egui::Context, id: Id, anchor: Rect, w: f32, h: f32) -> Pos2 {
    let screen = ctx.content_rect();
    let h = ctx.memory(|m| m.area_rect(id)).map_or(h, |r| r.height());
    let mut x = anchor.right() + 10.0;
    if x + w > screen.right() - 10.0 {
        x = anchor.left() - w - 10.0;
    }
    if x < 10.0 {
        // there's no room beside it: cover as little of it as possible (a wide one in the middle,
        // because its name can be at either end)
        x = match () {
            _ if anchor.width() > w => screen.center().x - w / 2.0,
            _ if anchor.center().x > screen.center().x => 10.0,
            _ => screen.right() - w - 10.0,
        };
        x = x.max(10.0);
    }
    pos2(x, anchor.top().clamp(10.0, (screen.bottom() - h - 10.0).max(10.0)))
}

/// The id of someone's own calendar: their email address.
fn primary(cals: &[Calendar]) -> Option<String> {
    cals.iter().find(|c| c.primary).map(|c| c.id.clone())
}

/// Others are invited, too: they're told about changes.
fn has_guests(ev: &Event) -> bool {
    ev.attendees.iter().any(|a| !a.is_self && !a.email.ends_with("calendar.google.com"))
}

pub(crate) fn describe_when(ev: &Event, h24: bool) -> String {
    let (a, b) = (ev.start_date(), ev.last_date());
    if a == b && ev.all_day {
        long_day(a)
    } else if ev.all_day {
        format!("{} – {}", month_day(a), month_day(b))
    } else if a == b {
        format!("{} · {}", long_day(a), fmt_time_range(&ev.start, &ev.end, h24))
    } else {
        format!("{}, {} – {}, {}", month_day(a), fmt_time(&ev.start, h24), month_day(ev.end.date_naive()), fmt_time(&ev.end, h24))
    }
}

impl App {
    pub fn save_settings(&mut self) {
        let was = self.read_notifications();
        self.settings.save();
        self.notifications_were = Settings::load().notifications;
        // the helper (and what it shows) goes by them, too
        if was.cal_visible == self.settings.cal_visible { notify::tell_agent() } else { notify::poke_agent() }
    }

    /// They may have been switched on or off from the tray. Gives back the settings as they're saved.
    fn read_notifications(&mut self) -> Settings {
        let saved = Settings::load();
        let now = saved.notifications;
        if now != std::mem::replace(&mut self.notifications_were, now) {
            self.settings.notifications = now;
        }
        saved
    }
}

/// Closing the window again within this time gives up what would be lost.
const SURE: StdDuration = StdDuration::from_secs(30);

impl App {
    /// What's typed in an open event or task, or a plan that was made by hand, would be gone with
    /// the window: says so, once.
    fn tells_of_draft(&mut self) -> bool {
        let card = self.quick.as_ref().map(|q| &q.ed).filter(|_| self.quick_typed());
        let (uid, text) = match self.editor.as_ref().filter(|e| e.has_changes()).or(card) {
            Some(ed) if ed.key.is_none() => (ed.uid, format!("This {} isn't saved yet. Closing the window again gives up on it.", ed.what())),
            Some(ed) => (ed.uid, format!("Your changes to this {} aren't saved yet. Closing the window again gives up on them.", ed.what())),
            None if matches!(self.modal, Some(Modal::Planner)) && self.planner.as_ref().is_some_and(|p| p.by_hand()) => {
                (0, "This plan isn't in your calendar yet. Closing the window again gives up on it.".to_string())
            }
            None => return false,
        };
        if self.told_draft.replace((uid, Instant::now())).is_some_and(|(told, at)| told == uid && at.elapsed() < SURE) {
            return false;
        }
        self.notify(text);
        true
    }

    /// Changes that can't get to Google right now would be lost: says so, once.
    fn tells_of_unsent(&mut self) -> bool {
        let lost = self.changes.count().saturating_sub(self.unsent.len()); // (the helper can add new tasks later)
        if !self.changes.waiting || lost == 0 || std::mem::replace(&mut self.told_unsent, true) {
            return false;
        }
        let what = if lost == 1 { "1 change isn't".to_string() } else { format!("{lost} changes aren't") };
        let why = if matches!(self.auth, AuthState::Ready) { "there's no internet connection" } else { "Google wants you to sign in again" };
        self.notify(format!("{what} in your Google calendar yet: {why}. Closing the window again gives up on that."));
        true
    }
}

impl crate::backend::App for App {
    fn logic(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        let focused = ctx.input(|i| i.focused);
        let back = !std::mem::replace(&mut self.had_focus, focused) && focused;
        if back {
            self.read_notifications();
            for t in self.toast.iter_mut().filter(|t| t.waits) {
                (t.waits, t.at) = (false, Instant::now());
            }
        }
        if !matches!(self.auth, AuthState::Ready) {
            return;
        }
        self.poll_schedule();
        // now and then, and when you come back to the window: something may be new on your phone
        let every = match self.missed {
            _ if self.offline => SYNC_OFFLINE,
            true if self.told_busy => SYNC_OFFLINE,
            true => SYNC_MISSED,
            false => SYNC_EVERY,
        };
        if self.missed {
            ctx.request_repaint_after(every);
        }
        let since = self.last_sync.elapsed();
        // (events that are still on their way would be asked for again: let them come first)
        let due = since > SYNC_EVERY || since > every && self.pending.is_empty();
        if due || back && since > SYNC_RETURN {
            if !self.offline {
                self.save_cache();
            }
            self.refresh();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.frame_nr += 1;
        let today = right_now().date_naive();
        if today != self.today {
            let was = std::mem::replace(&mut self.today, today);
            if self.cursor == was {
                self.cursor = today;
            }
            if self.mini == month_start(ym_of(was)) {
                self.mini = month_start(ym_of(today));
            }
            self.rebuild_tasks(); // upcoming repeats are shown from today on
        }
        self.pal = theme::pal(ctx.global_style().visuals.dark_mode);
        ctx.request_repaint_after(StdDuration::from_secs(30));
        self.cancel_drag(&ctx);
        // Esc while typing only leaves the text box, so a dialog with typed text isn't closed
        // (and the text lost) by one key. Without any changes it closes right away.
        if self.was_typing && ctx.input(|i| i.key_pressed(Key::Escape)) {
            let typed = match &self.editor {
                Some(e) => e.has_changes(),
                None => self.modal.as_ref().is_some_and(Modal::typed_in) || self.quick_typed(),
            };
            // egui already took the focus away; just keep the key from closing the dialog
            if typed && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
                crate::planui::cancel_typing(&ctx);
            }
        }

        match self.auth {
            AuthState::Ready => self.main_ui(ui),
            _ => self.login_ui(ui),
        }
        self.toast_ui(&ctx);
        self.was_typing = ctx.text_edit_focused();
    }

    fn may_close(&mut self) -> bool {
        !self.tells_of_draft() && !self.tells_of_unsent()
    }

    fn on_close(&mut self, window: Option<config::WindowPlace>) {
        if window.is_some() {
            self.settings.window = window;
        }
        self.save_settings();
        if let Some(p) = &self.planner {
            p.cfg.save();
        }
        self.unsaved = false;
    }

    /// Changes that are still on their way to Google have to arrive before the app ends.
    fn closed(&mut self, waited: StdDuration) -> Closed {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        if std::mem::take(&mut self.unsaved) {
            return Closed::Show;
        }
        if self.tells_of_unsent() {
            return Closed::Show;
        }
        let n = self.changes.count();
        if n > 0 && !self.changes.waiting && waited < StdDuration::from_secs(600) {
            return Closed::Wait;
        }
        if n > 0 {
            self.changes.stop();
            self.leave_tasks_to_helper();
        } else {
            self.save_cache(); // (otherwise it would show what isn't there)
        }
        Closed::Exit
    }
}
