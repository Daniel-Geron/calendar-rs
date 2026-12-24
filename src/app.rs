//! Application state, sync logic and the window chrome (top bar, sidebar, dialogs).

use crate::api::{Api, parse_time_value, time_json, time_json_tz};
use crate::auth;
use crate::backend::Closed;
use crate::bidi;
use crate::config::{self, ALL_VIEWS, Cache, ClientCreds, Settings, ThemePref, View};
use crate::editor::{Editor, describe_reminder, master_lines, strip_nulls};
use crate::model::*;
use crate::notify;
use crate::recur::{self, Rule};
use crate::theme::{self, Pal, bold, font, icon};
use crate::views;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use egui::{
    self, Align, Align2, Button, Color32, ComboBox, CornerRadius, FontId, Frame, Id, Key, Layout,
    Margin, Rect, RichText, Sense, Stroke, TextEdit, pos2, vec2,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration as StdDuration, Instant};

const SYNC_EVERY: StdDuration = StdDuration::from_secs(5 * 60);

/// Calendar colors offered in the sidebar menu (Google's current palette).
const CAL_COLORS: [u32; 24] = [
    0xd50000, 0xe67c73, 0xf4511e, 0xf6bf26, 0x33b679, 0x0b8043, 0x039be5, 0x3f51b5,
    0x7986cb, 0x8e24aa, 0x616161, 0x795548, 0xad1457, 0xd81b60, 0xef6c00, 0xf09300,
    0xe4c441, 0x7cb342, 0xc0ca33, 0x009688, 0x4285f4, 0xb39ddb, 0x9e69af, 0xa79b8e,
];

pub enum Msg {
    /// A sound file chosen for reminders.
    SoundPicked(String),
    SignedIn(Result<auth::Grant, String>),
    Calendars(Result<Vec<Calendar>, String>),
    Events { cal_id: String, months: Vec<Ym>, generation: u64, result: Result<Vec<Event>, String> },
    Saved { result: Result<Option<Event>, String>, old: Option<EvKey>, refetch: Vec<String> },
    Search { query: String, result: Result<Vec<Event>, String> },
    Master { key: EvKey, result: Result<Value, String> },
    CalendarsChanged(Result<String, String>),
    Tasks(Result<(Vec<crate::tasks::TaskList>, Vec<crate::tasks::GTask>), String>),
    /// A Google Tasks change finished; the text (if any) is shown as a toast.
    TaskDone(Result<String, String>),
    /// File picked and uploaded to Drive (None = dialog cancelled).
    Uploaded(Result<Option<Attachment>, String>),
    /// Day planner: a plan went into the calendar (the events it added and those it replaced).
    PlanAdded { cal: String, added: Vec<String>, removed: Vec<Event>, result: Result<(), crate::plansave::Failed> },
    /// … and out of it again.
    PlanUndone { cal: String, result: Result<(), crate::plansave::Failed> },
    /// An .ics file was chosen and read (file name, its events).
    IcsPicked(Result<(String, crate::ics::Parsed), String>),
    Panicked,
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
}

/// Dragging an all-day / multi-day event (or a month chip) by whole days.
#[derive(Clone)]
pub struct DayDrag {
    pub key: EvKey,
    pub grab: NaiveDate,
    pub cur: NaiveDate,
}

pub struct CreateDrag {
    pub day: NaiveDate,
    pub a: i64,
    pub b: i64,
}

pub struct Popup {
    pub key: EvKey,
    pub anchor: Rect,
    pub opened: u64,
    pub confirm_delete: bool,
}

#[derive(Clone)]
pub enum Undo {
    Restore(Event),
    Times { key: EvKey, start: DateTime<Local>, end: DateTime<Local> },
    /// A task chip that was dragged: its key now, and where it was.
    TaskMove { key: EvKey, start: DateTime<Local> },
    /// Day planner "Add to calendar": the events it added and the ones it replaced.
    Plan { cal: String, added: Vec<String>, removed: Vec<Event> },
    /// A Google task marked completed / not done.
    TaskToggle { list: String, id: String },
    /// A deleted Google task (added again as a new task).
    TaskRestore(crate::tasks::GTask),
    /// A deleted scheduled task.
    SchedRestore(crate::tasks::SchedTask),
    /// The editor, or the quick-create card (with its place), closed without saving.
    Discard(Box<Editor>, Option<Rect>),
}

pub struct Toast {
    pub msg: String,
    pub at: Instant,
    pub undo: Option<Undo>,
    /// It's about a plan on its way to Google: stays until that's done.
    pub busy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    This,
    Following,
    All,
}

pub struct SaveReq {
    pub body: Value,
    /// New recurrence lines if the repeat rule changed.
    pub new_rec: Option<Vec<String>>,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    pub all_day: bool,
    /// Optimistic local copy for "this event".
    pub local: Box<Event>,
}

pub enum ScopedOp {
    Save(Box<SaveReq>),
    Reschedule { start: DateTime<Local>, end: DateTime<Local> },
    Delete,
}

/// "This event / This and following / All events" for recurring events.
pub struct ScopeDialog {
    pub ev: Event,
    pub op: ScopedOp,
    pub allow_this: bool,
    pub choice: Scope,
}

/// What the background thread does for a recurring change.
enum SeriesOp {
    Save { body: Value, new_rec: Option<Vec<String>>, start: DateTime<Local>, end: DateTime<Local>, all_day: bool },
    Times { start: DateTime<Local>, end: DateTime<Local> },
    Delete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Notifications,
    Account,
}

/// How long Ctrl+Z still works after the toast with Undo has gone.
const UNDO_FOR: StdDuration = StdDuration::from_secs(300);

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub focus: bool,
    pub query: String,
    pub last_query: String,
    /// When the text last changed; a full search runs once typing pauses.
    pub typed_at: Option<Instant>,
    pub results: Option<Vec<Event>>,
    pub running: bool,
}

pub enum Modal {
    Settings,
    Help,
    GoTo { month: NaiveDate, text: String },
    NewCal { name: String },
    Subscribe { id: String },
    Labels,
    Planner,
    /// Events read from an .ics file, waiting for a calendar to go into.
    Import { name: String, items: Vec<crate::ics::Item>, skipped: usize, cal: String },
    Holidays,
}

#[derive(Clone)]
pub enum Action {
    Popup(EvKey, Rect),
    /// A click or drag (`drag`) on empty space, drawn at `anchor`.
    New { start: DateTime<Local>, end: DateTime<Local>, all_day: bool, anchor: Rect, drag: bool },
    GoDay(NaiveDate),
    /// The month view of the month `NaiveDate` is in (clicking a month name in the year view).
    GoMonth(NaiveDate),
    Reschedule { key: EvKey, start: DateTime<Local>, end: DateTime<Local> },
    MoveDays { key: EvKey, days: i64 },
    Recolor(EvKey, Option<String>),
    Duplicate(EvKey),
    ToTask(EvKey),
    Delete(EvKey),
    Edit(EvKey),
    /// A search result (may be outside the loaded months).
    OpenResult(Event, Rect),
}

pub struct App {
    pub ctx: egui::Context,
    pub tx: mpsc::Sender<Msg>,
    pub rx: mpsc::Receiver<Msg>,
    pub client: Option<ClientCreds>,
    pub api: Option<Arc<Api>>,
    pub auth: AuthState,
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
    pub editor: Option<Editor>,
    pub quick: Option<crate::quick::Quick>,
    pub drag: Option<DragState>,
    pub create_drag: Option<CreateDrag>,
    pub day_drag: Option<DayDrag>,
    pub toast: Option<Toast>,
    /// The latest undoable change, for Ctrl+Z after its toast is gone.
    last_undo: Option<(Undo, Instant)>,
    settings_tab: SettingsTab,
    /// How far the hour grid is scrolled (to keep the time under the mouse when zooming).
    pub grid_offset: f32,
    /// The next quick card opens as a task (chosen from the right-click menu on the grid).
    pub new_as_task: bool,
    /// Where the grid was right-clicked: day and minute of the slot under the menu.
    pub menu_slot: Option<(NaiveDate, i64)>,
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
    pub actions: Vec<Action>,
    pub pal: Pal,
    pub frame_nr: u64,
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
    pub gtasks: Vec<crate::tasks::GTask>,
    pub task_lists: Vec<crate::tasks::TaskList>,
    /// Tasks waiting for their time before they go to Google Tasks.
    pub schedule: Vec<crate::tasks::SchedTask>,
    pub schedule_checked: Instant,
    /// Times and repeat rules of Google tasks, which the Tasks API doesn't provide.
    pub task_meta: HashMap<String, crate::tasks::TaskMeta>,
    /// Missing permission / disabled API, shown as a banner.
    pub api_notice: Option<String>,
    pub notice_dismissed: bool,
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        theme::setup_fonts(&ctx);
        theme::setup_style(&ctx);
        let settings = Settings::load();
        apply_theme(&ctx, settings.theme);

        let (tx, rx) = mpsc::channel();
        let today = Local::now().date_naive();
        let demo = config::demo();
        let client = config::load_client();

        let mut app = Self {
            ctx: ctx.clone(),
            tx,
            rx,
            client: client.clone(),
            api: None,
            auth: AuthState::NoClient,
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
            editor: None,
            drag: None,
            create_drag: None,
            quick: None,
            scope_shown: false,
            day_drag: None,
            toast: None,
            last_undo: None,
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
            actions: vec![],
            pal: theme::pal(false),
            frame_nr: 0,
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
            api_notice: None,
            notice_dismissed: false,
        };

        if demo {
            crate::demo::fill(&mut app);
            app.auth = AuthState::Ready;
            return app;
        }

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
        if e.cal_id == crate::tasks::TASKS_CAL {
            // tasks can be dragged to another day or time (not upcoming repeats)
            use crate::taskui::TaskRef;
            return match crate::taskui::task_ref(&e.id) {
                Some(TaskRef::Google { .. }) => true,
                Some(TaskRef::Sched { id, .. }) => self.sched(&id).is_some_and(|s| s.rrule.is_none()),
                _ => false,
            };
        }
        self.cal(&e.cal_id).map(|c| c.writable).unwrap_or(false)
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
        let sid = ev.recurring_event_id.clone();
        for ((c, _), v) in self.buckets.iter_mut() {
            if *c == ev.cal_id {
                v.retain(|e| !(e.recurring_event_id == sid && from.is_none_or(|f| e.orig_start.unwrap_or(e.start) >= f)));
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
                let (s, weeks) = views::month_grid(c, self.settings.week_starts_monday);
                (s, s + Duration::days(weeks as i64 * 7 - 1))
            }
            View::Year => (
                NaiveDate::from_ymd_opt(c.year(), 1, 1).unwrap(),
                NaiveDate::from_ymd_opt(c.year(), 12, 31).unwrap(),
            ),
            View::Schedule => (c, c + Duration::days(59)),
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

    pub fn visible_days(&self) -> Vec<NaiveDate> {
        match self.settings.view {
            View::Day => vec![self.cursor],
            View::FourDays => {
                // a few days from the selected one, or whole weeks
                let s = if self.custom_weeks() { week_start(self.cursor, self.settings.week_starts_monday) } else { self.cursor };
                (0..self.custom_len()).map(|i| s + Duration::days(i)).collect()
            }
            _ => {
                let s = week_start(self.cursor, self.settings.week_starts_monday);
                (0..7)
                    .map(|i| s + Duration::days(i))
                    .filter(|d| {
                        self.settings.show_weekends
                            || !matches!(d.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun)
                    })
                    .collect()
            }
        }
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
        std::thread::spawn(move || {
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
        self.loaded.clear();
        self.pending.clear();
        self.masters.clear();
        self.generation += 1;
        self.spawn(|api| Msg::Calendars(api.calendars()));
        self.refresh_tasks();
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
            if cal == crate::tasks::TASKS_CAL || self.plan_cal.as_ref() == Some(&cal) {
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
            let generation = self.generation;
            self.spawn(move |api| {
                let result = api.events(&cal, tmin, tmax);
                Msg::Events { cal_id: cal, months, generation, result }
            });
        }
    }

    fn handle(&mut self, msg: Msg) {
        // (these don't come from `spawn`)
        if !matches!(msg, Msg::SignedIn(_) | Msg::IcsPicked(_) | Msg::SoundPicked(_)) {
            self.busy = self.busy.saturating_sub(1);
        }
        let reached_google = matches!(&msg, Msg::Calendars(Ok(_)) | Msg::Tasks(Ok(_)) | Msg::Events { result: Ok(_), .. });
        if reached_google && self.offline {
            self.offline = false;
            self.notify("Back online".into());
        }
        match msg {
            Msg::SignedIn(r) => match r {
                Ok(g) => {
                    if let Err(e) = auth::store_refresh_token(&g.refresh) {
                        self.notify(e);
                    }
                    let client = self.client.clone().expect("client");
                    self.api = Some(Arc::new(Api::new(client, g.refresh, Some((g.access, g.expires_in)))));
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
                }
            },
            Msg::Calendars(r) => match r {
                Ok(cals) => {
                    self.calendars = cals;
                    self.ensure_tasks_calendar();
                }
                Err(e) => self.on_error(e),
            },
            Msg::Events { cal_id, months, generation, result } => {
                if generation != self.generation {
                    return;
                }
                for m in &months {
                    self.pending.remove(&(cal_id.clone(), *m));
                    self.fetched.insert((cal_id.clone(), *m));
                }
                if self.plan_cal.as_ref() == Some(&cal_id) {
                    return; // (it's read again when the plan is in)
                }
                self.loaded.extend(months.iter().map(|m| (cal_id.clone(), *m)));
                match result {
                    Ok(evs) => {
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
                    Err(e) => self.on_error(e),
                }
            }
            Msg::Saved { result, old, refetch } => {
                match result {
                    Ok(ev) => {
                        if let Some(k) = old {
                            self.remove_local(&k);
                        }
                        if let Some(ev) = ev {
                            self.insert_local(ev);
                        }
                        if self.settings.notifications {
                            notify::poke_agent();
                        }
                    }
                    Err(e) => self.save_failed(e),
                }
                if !refetch.is_empty() {
                    self.masters.clear();
                }
                self.loaded.retain(|(c, _)| !refetch.contains(c));
            }
            Msg::Search { query, result } => {
                if query != self.search.last_query {
                    return;
                }
                self.search.running = false;
                match result {
                    Ok(mut v) => {
                        v.extend(self.task_matches(&query));
                        v.sort_by_key(|e| e.start);
                        self.search.results = Some(v);
                    }
                    Err(e) => self.on_error(e),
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
                    self.refresh();
                }
                Err(e) => self.save_failed(e),
            },
            Msg::Tasks(r) => match r {
                Ok((lists, tasks)) => {
                    self.task_lists = lists;
                    // forget times of tasks that no longer exist
                    let before = self.task_meta.len();
                    self.task_meta.retain(|k, _| tasks.iter().any(|t| &crate::tasks::series_key(&t.list, &t.title) == k));
                    if self.task_meta.len() != before {
                        crate::tasks::save_task_meta(&self.task_meta);
                    }
                    self.gtasks = tasks;
                    self.rebuild_tasks();
                }
                Err(e) => self.on_error(e),
            },
            Msg::TaskDone(r) => match r {
                Ok(m) => {
                    if !m.is_empty() {
                        self.notify(m);
                        self.refresh_tasks();
                    }
                }
                Err(e) => {
                    self.save_failed(e);
                    self.refresh_tasks();
                }
            },
            Msg::Uploaded(r) => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.uploading = ed.uploading.saturating_sub(1);
                    if let Ok(Some(a)) = &r {
                        ed.attachments.push(a.clone());
                    }
                }
                if let Err(e) = r {
                    self.on_error(e);
                }
            }
            Msg::PlanAdded { cal, added, removed, result } => self.on_plan_added(cal, added, removed, result),
            Msg::PlanUndone { cal, result } => self.on_plan_undone(cal, result),
            Msg::Panicked => self.notify("Something went wrong talking to Google.".into()),
            Msg::IcsPicked(r) => self.on_ics_picked(r),
            Msg::SoundPicked(path) => {
                self.settings.notify_sound_file = path;
                self.settings.notify_sound_kind = crate::config::NotifySound::Custom;
                self.settings.save();
                crate::sound::play(&self.settings, false);
            }
        }
    }

    /// A change the user made didn't reach Google: always say so, even if already offline.
    pub fn save_failed(&mut self, e: String) {
        self.unsaved = true;
        if e.starts_with("Network error") {
            self.offline = true;
            self.notify("Couldn't save: no internet connection. Try again when you're back online.".into());
        } else {
            self.on_error(e);
        }
    }

    fn on_error(&mut self, e: String) {
        if e == crate::api::NEED_SCOPE || e.starts_with(crate::api::API_OFF) {
            if !self.notice_dismissed {
                self.api_notice = Some(e);
            }
            return;
        }
        if e.starts_with("Network error") {
            // background syncs keep failing while offline: say it once
            if !self.offline {
                self.offline = true;
                self.notify("You're offline. Showing saved events.".into());
            }
            return;
        }
        if e == auth::REAUTH {
            auth::clear_refresh_token();
            self.api = None;
            self.auth = AuthState::SignedOut;
        }
        self.notify(e);
    }

    pub fn notify(&mut self, s: String) {
        self.drop_toast();
        self.toast = Some(Toast { msg: s, at: Instant::now(), undo: None, busy: false });
    }

    pub fn notify_busy(&mut self, s: String) {
        self.notify(s);
        self.toast.iter_mut().for_each(|t| t.busy = true);
    }

    pub fn notify_undo(&mut self, s: &str, undo: Undo) {
        self.last_undo = None;
        self.toast = Some(Toast { msg: s.into(), at: Instant::now(), undo: Some(undo), busy: false });
    }

    /// Takes the toast off the screen; Ctrl+Z can still undo what it offered to.
    fn drop_toast(&mut self) {
        if let Some(Toast { undo: Some(u), at, .. }) = self.toast.take() {
            self.last_undo = Some((u, at));
        }
    }

    /// A change that can't be undone was made, so Ctrl+Z must not undo an older one instead.
    pub fn forget_undo(&mut self) {
        self.last_undo = None;
        if self.toast.as_ref().is_some_and(|t| t.undo.is_some()) {
            self.toast = None;
        }
    }

    /// Ctrl+Z
    fn undo_last(&mut self) {
        self.drop_toast();
        match self.last_undo.take().filter(|(_, at)| at.elapsed() < UNDO_FOR) {
            Some((u, _)) => self.undo(u),
            None => self.notify("Nothing to undo".into()),
        }
    }

    pub fn start_sign_in(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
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
        notify::stop_agent();
        self.gtasks.clear();
        Cache::delete();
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
        self.auth = if self.client.is_some() { AuthState::SignedOut } else { AuthState::NoClient };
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

    pub fn mutate(&mut self, old: Option<EvKey>, refetch: Vec<String>, f: impl FnOnce(&Api) -> Result<Option<Event>, String> + Send + 'static) {
        self.spawn(move |api| Msg::Saved { result: f(api), old, refetch });
    }

    fn reschedule(&mut self, key: EvKey, start: DateTime<Local>, end: DateTime<Local>, with_undo: bool) {
        let Some(mut ev) = self.find_event(&key) else { return };
        let (os, oe) = (ev.start, ev.end);
        let all_day = ev.all_day;
        ev.start = start;
        ev.end = end;
        self.insert_local(ev);
        if with_undo {
            self.notify_undo("Event updated", Undo::Times { key: key.clone(), start: os, end: oe });
        }
        if self.demo {
            return;
        }
        let body = json!({ "start": time_json(all_day, &start), "end": time_json(all_day, &end) });
        let (c, i) = key;
        self.mutate(None, vec![c.clone()], move |api| api.patch(&c, &i, &body).map(Some));
    }

    pub fn request_reschedule(&mut self, key: EvKey, start: DateTime<Local>, end: DateTime<Local>) {
        let Some(ev) = self.find_event(&key) else { return };
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return self.move_task(&ev, start, true);
        }
        if ev.recurring() {
            self.scope = Some(ScopeDialog { ev, op: ScopedOp::Reschedule { start, end }, allow_this: true, choice: Scope::This });
        } else {
            self.reschedule(key, start, end, true);
        }
    }

    /// Deleting it asks first: only this one, this and future ones, or all.
    pub fn asks_which(&self, ev: &Event) -> bool {
        use crate::taskui::{TaskRef, task_ref};
        if ev.cal_id != crate::tasks::TASKS_CAL {
            return ev.recurring();
        }
        matches!(task_ref(&ev.id), Some(TaskRef::Sched { id, .. }) if self.sched(&id).is_some_and(|s| s.rrule.is_some()))
    }

    pub fn request_delete(&mut self, key: EvKey) {
        let Some(ev) = self.find_event(&key) else { return };
        if let Some(r) = crate::taskui::task_ref(&ev.id).filter(|_| ev.cal_id == crate::tasks::TASKS_CAL) {
            if self.asks_which(&ev) {
                self.popup = None;
                self.scope = Some(ScopeDialog { ev, op: ScopedOp::Delete, allow_this: true, choice: Scope::This });
                return;
            }
            return self.delete_task(r);
        }
        self.popup = None;
        if ev.recurring() {
            self.scope = Some(ScopeDialog { ev, op: ScopedOp::Delete, allow_this: true, choice: Scope::This });
        } else {
            self.delete_event(ev);
        }
    }

    fn delete_event(&mut self, ev: Event) {
        let key = ev.key();
        self.remove_local(&key);
        self.notify_undo("Event deleted", Undo::Restore(ev));
        if self.demo {
            return;
        }
        let (c, i) = key;
        self.mutate(None, vec![c.clone()], move |api| api.delete(&c, &i).map(|_| None));
    }

    /// After "Convert to task" saved the task: remove the event it was made from. A repeating
    /// event made into a repeating task loses this and the following occurrences (the past ones
    /// stay); otherwise just this one.
    pub fn finish_convert(&mut self, ev: Event, remove: bool, repeating: bool) {
        if !remove || !self.writable(&ev) {
            return;
        }
        if ev.recurring() {
            let scope = if repeating { Scope::Following } else { Scope::This };
            let d = ScopeDialog { ev, op: ScopedOp::Delete, allow_this: true, choice: scope };
            self.run_scoped(d, scope);
            return;
        }
        let key = ev.key();
        self.remove_local(&key);
        self.notify_undo("Converted to a task", Undo::Restore(ev));
        if self.demo {
            return;
        }
        let (c, i) = key;
        self.mutate(None, vec![c.clone()], move |api| api.delete(&c, &i).map(|_| None));
    }

    fn undo(&mut self, u: Undo) {
        match u {
            Undo::Restore(ev) => {
                self.insert_local(ev.clone());
                self.notify("Event restored".into());
                if self.demo {
                    return;
                }
                let c = ev.cal_id.clone();
                self.mutate(Some(ev.key()), vec![c], move |api| api.restore(&ev).map(Some));
            }
            Undo::Times { key, start, end } => {
                self.reschedule(key, start, end, false);
                self.notify("Change undone".into());
            }
            Undo::Plan { cal, added, removed } => self.undo_plan(cal, added, removed),
            Undo::TaskToggle { list, id } => {
                self.toggle_task_inner(list, id);
                self.notify("Change undone".into());
            }
            Undo::TaskRestore(t) => self.restore_gtask(t),
            Undo::Discard(ed, card) => self.reopen_editor(*ed, card),
            Undo::SchedRestore(t) => {
                self.change_schedule(move |v| {
                    v.retain(|x| x.id != t.id);
                    v.push(t);
                });
                self.rebuild_tasks();
                self.kick_agent();
                self.notify("Task restored".into());
            }
            Undo::TaskMove { key, start } => {
                if let Some(ev) = self.find_event(&key) {
                    self.move_task(&ev, start, false);
                    self.notify("Change undone".into());
                }
            }
        }
    }

    fn run_scoped(&mut self, d: ScopeDialog, scope: Scope) {
        self.forget_undo();
        let ev = d.ev;
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return self.delete_sched(&ev, scope);
        }
        let key = ev.key();
        match (&d.op, scope) {
            (ScopedOp::Delete, Scope::This) => {
                self.remove_local(&key);
                self.notify_undo("Event deleted", Undo::Restore(ev.clone()));
            }
            (ScopedOp::Delete, Scope::Following) => {
                self.remove_series_local(&ev, Some(ev.orig_start.unwrap_or(ev.start)));
                self.notify("Events deleted".into());
            }
            (ScopedOp::Delete, Scope::All) => {
                self.remove_series_local(&ev, None);
                self.notify("Events deleted".into());
            }
            (ScopedOp::Reschedule { start, end }, Scope::This) => {
                let mut e = ev.clone();
                e.start = *start;
                e.end = *end;
                self.insert_local(e);
                self.notify_undo("Event updated", Undo::Times { key: key.clone(), start: ev.start, end: ev.end });
            }
            (ScopedOp::Save(req), Scope::This) => {
                self.insert_local((*req.local).clone());
                self.notify("Event saved".into());
            }
            _ => self.notify("Updating the series…".into()),
        }
        if self.demo {
            return;
        }
        if let Some(sid) = &ev.recurring_event_id {
            self.masters.remove(&(ev.cal_id.clone(), sid.clone()));
        }
        let op = match d.op {
            ScopedOp::Delete => SeriesOp::Delete,
            ScopedOp::Reschedule { start, end } => SeriesOp::Times { start, end },
            ScopedOp::Save(r) => SeriesOp::Save { body: r.body, new_rec: r.new_rec, start: r.start, end: r.end, all_day: r.all_day },
        };
        let tz = self.cal(&ev.cal_id).and_then(|c| c.time_zone.clone());
        let cal = ev.cal_id.clone();
        self.mutate(None, vec![cal], move |api| run_series(api, &ev, op, scope, tz));
    }

    fn rsvp(&mut self, key: EvKey, status: &str) {
        let Some(mut ev) = self.find_event(&key) else { return };
        for a in ev.attendees.iter_mut().filter(|a| a.is_self) {
            a.status = status.to_string();
        }
        let attendees: Vec<Value> = ev
            .attendees
            .iter()
            .map(|a| json!({ "email": a.email, "responseStatus": a.status, "optional": a.optional }))
            .collect();
        self.insert_local(ev);
        if self.demo {
            return;
        }
        let body = json!({ "attendees": attendees });
        let (c, i) = key;
        self.mutate(None, vec![c.clone()], move |api| api.patch(&c, &i, &body).map(Some));
    }

    fn recolor(&mut self, key: EvKey, color: Option<String>) {
        let Some(mut ev) = self.find_event(&key) else { return };
        ev.color_id = color.clone();
        self.insert_local(ev);
        if self.demo {
            return;
        }
        let body = json!({ "colorId": color });
        let (c, i) = key;
        self.mutate(None, vec![], move |api| api.patch(&c, &i, &body).map(Some));
    }

    fn set_calendar_color(&mut self, id: &str, color: [u8; 3]) {
        if let Some(c) = self.calendars.iter_mut().find(|c| c.id == id) {
            c.color = color;
        }
        if self.demo {
            return;
        }
        let id = id.to_string();
        self.mutate(None, vec![], move |api| api.set_calendar_color(&id, color).map(|_| None));
    }

    /// Opens the small card for an event in the next hour, next to `anchor` unless the view
    /// on screen draws the event.
    fn new_at_next_hour(&mut self, anchor: Rect) {
        let now = Local::now();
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
        let cals: Vec<String> = self.calendars.iter().filter(|c| self.cal_visible(c) && c.id != crate::tasks::TASKS_CAL).map(|c| c.id.clone()).collect();
        let min = (Local::now() - Duration::days(365 * 2)).with_timezone(&Utc);
        let max = (Local::now() + Duration::days(365 * 2)).with_timezone(&Utc);
        self.spawn(move |api| {
            let mut all = vec![];
            for c in cals {
                match api.search(&c, &q, min, max) {
                    Ok(v) => all.extend(v),
                    Err(e) => return Msg::Search { query: q, result: Err(e) },
                }
            }
            all.sort_by_key(|e| e.start);
            Msg::Search { query: q, result: Ok(all) }
        });
    }

    /// Search-as-you-type: shows matches among the loaded events right away.
    fn search_typed(&mut self) {
        self.popup = None;
        let q = self.search.query.trim().to_string();
        self.search.running = false;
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
        let shown: HashSet<&str> = self.calendars.iter().filter(|c| self.cal_visible(c)).map(|c| c.id.as_str()).collect();
        let mut seen = HashSet::new();
        let mut v: Vec<Event> = self
            .buckets
            .iter()
            .filter(|((c, _), _)| shown.contains(c.as_str()))
            .flat_map(|(_, v)| v)
            .filter(|e| {
                (e.title.to_lowercase().contains(&ql) || e.location.to_lowercase().contains(&ql) || e.description.to_lowercase().contains(&ql))
                    && seen.insert(e.key())
            })
            .cloned()
            .collect();
        v.sort_by_key(|e| e.start);
        v
    }

    /// Tasks (from the Tasks calendar, which Google's event search doesn't cover) matching a query.
    fn task_matches(&self, q: &str) -> Vec<Event> {
        if !self.calendars.iter().any(|c| c.id == crate::tasks::TASKS_CAL && self.cal_visible(c)) {
            return vec![];
        }
        let ql = q.to_lowercase();
        let mut seen = HashSet::new();
        self.buckets
            .iter()
            .filter(|((c, _), _)| c == crate::tasks::TASKS_CAL)
            .flat_map(|(_, v)| v)
            .filter(|e| (e.title.to_lowercase().contains(&ql) || e.description.to_lowercase().contains(&ql)) && seen.insert(e.id.clone()))
            .cloned()
            .collect()
    }

    pub fn close_search(&mut self) {
        self.search = Search::default();
    }

    // ------------------------------------------------------------------ navigation

    pub fn step(&mut self, dir: i32) {
        self.cursor = match self.settings.view {
            View::Day => self.cursor + Duration::days(dir as i64),
            View::FourDays => self.cursor + Duration::days(self.custom_len() * dir as i64),
            View::Week => self.cursor + Duration::days(7 * dir as i64),
            View::Month => add_months(self.cursor, dir),
            View::Year => add_months(self.cursor, 12 * dir),
            View::Schedule => self.cursor + Duration::days(30 * dir as i64),
        };
        self.mini = month_start(ym_of(self.cursor));
        self.popup = None;
    }

    fn go_today(&mut self) {
        self.cursor = self.today;
        self.mini = month_start(ym_of(self.today));
        self.scroll_to_now = true;
        self.popup = None;
    }

    pub fn go_to(&mut self, d: NaiveDate) {
        self.cursor = d;
        self.mini = month_start(ym_of(d));
        self.popup = None;
        self.close_search();
    }

    fn set_view(&mut self, v: View) {
        self.close_search();
        if self.settings.view != v {
            self.settings.view = v;
            self.scroll_to_now = true;
            self.popup = None;
            self.settings.save();
        }
    }

    fn period_label(&self) -> String {
        let c = self.cursor;
        match self.settings.view {
            View::Day => c.format("%B %-d, %Y").to_string(),
            View::Month | View::Schedule => c.format("%B %Y").to_string(),
            View::Year => c.format("%Y").to_string(),
            View::Week | View::FourDays => {
                let days = self.visible_days();
                let (a, b) = (days[0], *days.last().unwrap());
                if a.month() == b.month() {
                    a.format("%B %Y").to_string()
                } else if a.year() == b.year() {
                    format!("{} – {}", a.format("%b"), b.format("%b %Y"))
                } else {
                    format!("{} – {}", a.format("%b %Y"), b.format("%b %Y"))
                }
            }
        }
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
        let pressed: Vec<Key> = ctx.input(|i| {
            if i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command {
                return vec![];
            }
            [
                Key::T, Key::D, Key::W, Key::M, Key::A, Key::X, Key::Y, Key::J, Key::K, Key::N, Key::P,
                Key::C, Key::R, Key::Escape, Key::Delete, Key::Backspace, Key::E, Key::ArrowLeft,
                Key::ArrowRight, Key::Slash, Key::Questionmark, Key::S, Key::G, Key::L,
            ]
            .into_iter()
            .filter(|k| i.key_pressed(*k))
            .collect()
        });
        for k in pressed {
            match k {
                Key::T => self.go_today(),
                Key::D => self.set_view(View::Day),
                Key::W => self.set_view(View::Week),
                Key::M => self.set_view(View::Month),
                Key::A => self.set_view(View::Schedule),
                Key::X => self.set_view(View::FourDays),
                Key::Y => self.set_view(View::Year),
                Key::J | Key::N | Key::ArrowRight => self.step(1),
                Key::K | Key::P | Key::ArrowLeft => self.step(-1),
                Key::C => {
                    // near the top middle, unless the view shows the new event
                    let c = ctx.content_rect().center_top();
                    self.new_at_next_hour(Rect::from_min_size(pos2(c.x - 190.0, c.y + 130.0), vec2(1.0, 1.0)));
                }
                Key::R => self.refresh(),
                Key::Slash => {
                    self.search.open = true;
                    self.search.focus = true;
                }
                Key::Questionmark => self.modal = Some(Modal::Help),
                Key::S => self.modal = Some(Modal::Settings),
                Key::L => self.open_planner(),
                Key::G => self.modal = Some(Modal::GoTo { month: month_start(ym_of(self.cursor)), text: String::new() }),
                Key::Escape => {
                    if self.popup.is_some() {
                        self.popup = None;
                    } else if self.search.open {
                        self.close_search();
                    }
                }
                Key::Delete | Key::Backspace => {
                    if let Some(ev) = self.popup.as_ref().and_then(|p| self.find_event(&p.key)) {
                        if ev.cal_id != crate::tasks::TASKS_CAL && !self.writable(&ev) {
                            // someone else's calendar
                        } else if self.asks_which(&ev) {
                            self.actions.push(Action::Delete(ev.key()));
                        } else if let Some(p) = &mut self.popup {
                            p.confirm_delete = true;
                        }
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
                    self.popup = Some(Popup { key, anchor, opened: self.frame_nr, confirm_delete: false })
                }
                Action::OpenResult(ev, anchor) => {
                    let key = ev.key();
                    if self.find_event(&key).is_none() {
                        self.insert_local(ev);
                    }
                    self.popup = Some(Popup { key, anchor, opened: self.frame_nr, confirm_delete: false });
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
                Action::Reschedule { key, start, end } => self.request_reschedule(key, start, end),
                Action::MoveDays { key, days } => {
                    if let Some(ev) = self.find_event(&key) {
                        let (s, e) = if ev.all_day {
                            (local_midnight(ev.start_date() + Duration::days(days)), local_midnight(ev.end.date_naive() + Duration::days(days)))
                        } else {
                            let s = local_at(ev.start_date() + Duration::days(days), minute_of_day(&ev.start) as i64);
                            (s, s + (ev.end - ev.start))
                        };
                        self.request_reschedule(key, s, e);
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
                    if let Some(ev) = self.find_event(&key).filter(|e| e.cal_id == crate::tasks::TASKS_CAL || self.writable(e)) {
                        self.open_edit(&ev);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ UI

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if icon_button(ui, icon::MENU, "Main menu").clicked() {
                self.settings.sidebar = !self.settings.sidebar;
                self.settings.save();
            }
            ui.add_space(4.0);
            views::logo(ui, 30.0, self.today.day());
            ui.label(RichText::new("Calendar").size(21.0).color(pal.text));
            ui.add_space(28.0);
            let today_btn = Button::new(RichText::new("Today").size(14.0))
                .corner_radius(CornerRadius::same(18))
                .stroke(Stroke::new(1.0, pal.line))
                .fill(Color32::TRANSPARENT)
                .min_size(vec2(76.0, 36.0));
            if ui.add(today_btn).on_hover_text(self.today.format("%A, %B %-d (T)").to_string()).clicked() {
                self.go_today();
                self.close_search();
            }
            ui.add_space(8.0);
            if icon_button(ui, icon::LEFT, "Previous").clicked() {
                self.step(-1);
            }
            if icon_button(ui, icon::RIGHT, "Next").clicked() {
                self.step(1);
            }
            ui.add_space(8.0);
            let label = ui.add(egui::Label::new(RichText::new(self.period_label()).size(21.0).color(pal.text)).sense(Sense::click()));
            if label.on_hover_text("Go to date (G)").clicked() {
                self.modal = Some(Modal::GoTo { month: month_start(ym_of(self.cursor)), text: String::new() });
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::SETTINGS, "Settings (S)").clicked() {
                    self.modal = Some(Modal::Settings);
                }
                if icon_button(ui, icon::HELP, "Keyboard shortcuts (?)").clicked() {
                    self.modal = Some(Modal::Help);
                }
                ui.add_space(6.0);
                let mut view = self.settings.view;
                ComboBox::from_id_salt("view")
                    .selected_text(RichText::new(self.view_label(view)).size(14.0))
                    .width(118.0)
                    .height(280.0)
                    .show_ui(ui, |ui| {
                        for v in ALL_VIEWS {
                            ui.selectable_value(&mut view, v, format!("{:<10}{}", self.view_label(v), v.key()));
                        }
                    });
                if view != self.settings.view || (self.search.results.is_some() && view != self.settings.view) {
                    self.set_view(view);
                }
                ui.add_space(4.0);
                if !self.demo && icon_button(ui, icon::REFRESH, "Refresh (R)").clicked() {
                    self.refresh();
                }
                if self.search.open {
                    let r = bidi::text_edit(ui, &mut self.search.query, font(14.0), false, "search", |t| {
                        t.hint_text("Search events").desired_width(220.0).margin(Margin::symmetric(10, 7))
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
                } else if icon_button(ui, icon::SEARCH, "Search (/)").clicked() {
                    self.search.open = true;
                    self.search.focus = true;
                }
                if self.busy > 0 || !self.pending.is_empty() {
                    ui.add(egui::Spinner::new().size(16.0).color(pal.dim));
                }
            });
        });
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
            self.cursor = d;
            self.popup = None;
            self.close_search();
        }
        ui.add_space(14.0);
        self.world_clock_ui(ui);

        egui::ScrollArea::vertical().id_salt("cals").auto_shrink([false, false]).show(ui, |ui| {
            let is_tasks = |c: &Calendar| c.id == crate::tasks::TASKS_CAL;
            let mine: Vec<Calendar> = self.calendars.iter().filter(|c| c.writable || is_tasks(c)).cloned().collect();
            let other: Vec<Calendar> = self.calendars.iter().filter(|c| !c.writable && !is_tasks(c)).cloned().collect();
            for (i, (title, list)) in [("My calendars", mine), ("Other calendars", other)].into_iter().enumerate() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).font(bold(14.0)).color(pal.text));
                    if !self.calendars.is_empty() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if i == 1 {
                                ui.menu_button(RichText::new(icon::ADD).size(12.0), |ui| {
                                    if !self.demo && ui.button("Subscribe to calendar").clicked() {
                                        self.modal = Some(Modal::Subscribe { id: String::new() });
                                        ui.close();
                                    }
                                    if ui.button("Browse holiday calendars").clicked() {
                                        self.modal = Some(Modal::Holidays);
                                        ui.close();
                                    }
                                    if !self.demo && ui.button("Create new calendar").clicked() {
                                        self.modal = Some(Modal::NewCal { name: String::new() });
                                        ui.close();
                                    }
                                    if ui.button("Import events from a file (.ics)").clicked() {
                                        self.start_import();
                                        ui.close();
                                    }
                                })
                                .response
                                .on_hover_text("Add other calendars");
                            }
                        });
                    }
                });
                ui.add_space(2.0);
                for c in list {
                    let vis = self.cal_visible(&c);
                    let resp = views::calendar_row(ui, &c, vis, pal);
                    if resp.clicked() {
                        self.settings.cal_visible.insert(c.id.clone(), !vis);
                        self.settings.save();
                    }
                    if is_tasks(&c) {
                        resp.on_hover_text("Google Tasks with a date, and tasks waiting to be added");
                        continue;
                    }
                    resp.context_menu(|ui| {
                        ui.set_min_width(200.0);
                        if ui.button("Display this only").clicked() {
                            for o in &self.calendars {
                                self.settings.cal_visible.insert(o.id.clone(), o.id == c.id);
                            }
                            self.settings.save();
                            ui.close();
                        }
                        if ui.button("Show all calendars").clicked() {
                            for o in &self.calendars {
                                self.settings.cal_visible.insert(o.id.clone(), true);
                            }
                            self.settings.save();
                            ui.close();
                        }
                        ui.separator();
                        ui.label(RichText::new("Color").size(12.0).color(pal.dim));
                        let mut pick = None;
                        egui::Grid::new(("calcol", &c.id)).spacing(vec2(4.0, 4.0)).show(ui, |ui| {
                            for (k, hex) in CAL_COLORS.iter().enumerate() {
                                let col = [(hex >> 16) as u8, (hex >> 8) as u8, *hex as u8];
                                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                                ui.painter().circle_filled(r.center(), 9.0, rgb(col));
                                if c.color == col {
                                    ui.painter().text(r.center(), Align2::CENTER_CENTER, icon::CHECK, font(10.0), theme::on_color(rgb(col)));
                                } else if resp.hovered() {
                                    ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.5, pal.text));
                                }
                                if resp.clicked() {
                                    pick = Some(col);
                                }
                                if k % 6 == 5 {
                                    ui.end_row();
                                }
                            }
                        });
                        if let Some(col) = pick {
                            self.set_calendar_color(&c.id, col);
                            ui.close();
                        }
                        ui.separator();
                        ui.label(RichText::new(&c.id).size(11.0).color(pal.dim));
                    });
                }
                ui.add_space(8.0);
            }
            if self.calendars.is_empty() {
                ui.label(RichText::new("Loading calendars…").color(pal.dim));
            }
            self.undated_tasks_ui(ui);
        });
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        egui::CentralPanel::no_frame().frame(Frame::new().fill(pal.side)).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.16).max(20.0));
                views::logo(ui, 72.0, self.today.day());
                ui.add_space(12.0);
                ui.label(RichText::new("Calendar").size(30.0).color(pal.text));
                ui.label(RichText::new("A lightweight, native Google Calendar client").color(pal.dim));
                ui.add_space(28.0);

                match &self.auth {
                    AuthState::NoClient => self.setup_card(ui),
                    AuthState::SignedOut => {
                        let b = Button::new(RichText::new("Sign in with Google").size(15.0).color(pal.on_accent))
                            .fill(pal.accent)
                            .corner_radius(CornerRadius::same(20))
                            .min_size(vec2(220.0, 42.0));
                        if ui.add(b).clicked() {
                            self.start_sign_in();
                        }
                        ui.add_space(10.0);
                        ui.label(RichText::new("Opens your default browser. Nothing else is installed or embedded.").size(12.0).color(pal.dim));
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
            });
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
                        "APIs & Services → Library → enable \"Google Calendar API\".",
                        "OAuth consent screen → External → add your Gmail address as a test user (or publish the app so sign-ins don't expire after 7 days).",
                        "Credentials → Create credentials → OAuth client ID → Application type \"Desktop app\" → Download JSON.",
                        "Put the downloaded client_secret_….json file in the folder below, then click Continue.",
                    ];
                    for (i, s) in steps.iter().enumerate() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("{}.", i + 1)).font(bold(14.0)).color(pal.accent));
                            ui.label(*s);
                        });
                    }
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace().color(pal.dim)).selectable(true));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open Google Cloud Console").clicked() {
                            let _ = open::that_detached("https://console.cloud.google.com/apis/credentials");
                        }
                        if ui.button("Open folder").clicked() {
                            let _ = open::that_detached(&dir);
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

        egui::Panel::top("top")
            .frame(Frame::new().fill(pal.side).inner_margin(Margin { left: 10, right: 14, top: 8, bottom: 8 }))
            .show_separator_line(false)
            .resizable(false)
            .show(ui, |ui| self.top_bar(ui));

        // the sidebar slides in and out
        let mut sidebar = self.settings.sidebar;
        egui::Panel::left("side")
            .exact_size(256.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(pal.side).inner_margin(Margin { left: 14, right: 14, top: 2, bottom: 8 }))
            .show_collapsible(ui, &mut sidebar, |ui| self.sidebar(ui));
        let side_open = ctx.animate_bool_with_time(Id::unique("side_margin"), self.settings.sidebar, crate::anim::DUR);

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
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.toast else { return };
        if !(t.busy && self.plan_cal.is_some()) {
            let age = t.at.elapsed();
            let life = StdDuration::from_secs(if t.undo.is_some() { 8 } else { 6 });
            if age > life {
                self.drop_toast();
                return;
            }
            ctx.request_repaint_after(life - age);
        }
        let msg = t.msg.clone();
        let undo = t.undo.clone();
        let mut close = false;
        let mut do_undo = false;
        // (the planner has its buttons down there)
        let (place, off) = if matches!(self.modal, Some(Modal::Planner)) { (Align2::CENTER_TOP, vec2(0.0, 28.0)) } else { (Align2::LEFT_BOTTOM, vec2(24.0, -24.0)) };
        let shown = egui::Area::new(Id::unique("toast"))
            .anchor(place, off)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(0x30, 0x30, 0x30))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_max_width(480.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&msg).color(Color32::from_rgb(0xf2, 0xf2, 0xf2)));
                            if undo.is_some() {
                                ui.add_space(12.0);
                                let b = Button::new(RichText::new("Undo").font(bold(14.0)).color(Color32::from_rgb(0xa8, 0xc7, 0xfa))).frame(false);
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
            self.toast = None;
            if let Some(u) = undo {
                self.undo(u);
            }
        } else if close {
            self.drop_toast();
        }
    }

    fn popup_ui(&mut self, ctx: &egui::Context) {
        let Some(mut p) = self.popup.take() else { return };
        let Some(ev) = self.find_event(&p.key) else { return };
        if ev.cal_id == crate::tasks::TASKS_CAL {
            return self.task_popup(ctx, p, ev);
        }
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let writable = self.writable(&ev);
        let color = self.ev_color(&ev);
        let cal = self.cal(&ev.cal_id).cloned().unwrap_or_default();
        let rule = ev
            .recurring_event_id
            .as_ref()
            .and_then(|s| self.masters.get(&(ev.cal_id.clone(), s.clone())))
            .and_then(|m| master_lines(m).into_iter().find(|l| l.starts_with("RRULE:")))
            .and_then(|l| Rule::parse(&l));

        let w = 410.0;
        let screen = ctx.content_rect();
        let mut pos = pos2(p.anchor.right() + 10.0, p.anchor.top());
        if pos.x + w > screen.right() - 10.0 {
            pos.x = p.anchor.left() - w - 10.0;
        }
        if pos.x < 10.0 {
            pos.x = (screen.center().x - w / 2.0).max(10.0);
        }
        pos.y = pos.y.clamp(10.0, (screen.bottom() - 380.0).max(10.0));

        let mut keep = true;
        let mut edit = false;
        let mut delete = false;
        let mut rsvp: Option<&'static str> = None;

        let resp = egui::Window::new("event")
            .id(Id::unique("event_popup"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos)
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
                    ui.menu_button(RichText::new(icon::MORE).size(15.0), |ui| {
                        self.event_menu(ui, &ev);
                    })
                    .response
                    .on_hover_text("Options");
                    if icon_button(ui, icon::TASK, "Convert to task").clicked() {
                        self.actions.push(Action::ToTask(ev.key()));
                    }
                    if writable {
                        if icon_button(ui, icon::DELETE, "Delete event (Del)").clicked() {
                            if ev.recurring() {
                                delete = true; // asks which events
                            } else {
                                p.confirm_delete = true;
                            }
                        }
                        if icon_button(ui, icon::EDIT, "Edit event (E)").clicked() {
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

                ui.horizontal_top(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(40.0, 28.0), Sense::hover());
                    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(16.0, 16.0)), 4, color);
                    ui.vertical(|ui| {
                        let r = bidi_text(ui, &ev.title_or_default(), font(21.0), pal.text, 4);
                        if ev.declined() {
                            ui.painter().hline(r.x_range(), r.top() + 14.0, Stroke::new(1.5, pal.text));
                        }
                        ui.label(RichText::new(describe_when(&ev, h24)).color(pal.dim));
                        if ev.recurring() {
                            let txt = rule.as_ref().map(|r| r.describe(ev.start_date())).unwrap_or_else(|| "Recurring event".into());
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
                        ui.label(RichText::new(m.trim_start_matches("https://")).size(12.0).color(pal.dim));
                    });
                }
                if !ev.location.is_empty() {
                    row(ui, icon::PIN, &mut |ui| {
                        let r = bidi_text(ui, &ev.location, font(14.0), pal.accent, 3);
                        let resp = ui.interact(r, Id::unique(("loc", &ev.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.on_hover_text("Open in Maps").clicked() {
                            let url = if is_web_link(&ev.location) {
                                ev.location.clone()
                            } else {
                                format!("https://www.google.com/maps/search/?api=1&query={}", auth::enc(&ev.location))
                            };
                            let _ = open_web(&url);
                        }
                    });
                }
                if !ev.attendees.is_empty() {
                    row(ui, icon::PEOPLE, &mut |ui| {
                        let yes = ev.attendees.iter().filter(|a| a.status == "accepted").count();
                        let no = ev.attendees.iter().filter(|a| a.status == "declined").count();
                        let wait = ev.attendees.iter().filter(|a| a.status == "needsAction").count();
                        ui.label(format!("{} guests", ev.attendees.len()));
                        ui.label(RichText::new(format!("{yes} yes, {no} no, {wait} awaiting")).size(12.0).color(pal.dim));
                        if ev.guests_can_see || ev.self_organizer {
                            for a in ev.attendees.iter().take(12) {
                                let (mark, c) = match a.status.as_str() {
                                    "accepted" => (icon::CHECK, Color32::from_rgb(0x1e, 0x8e, 0x3e)),
                                    "declined" => (icon::CLOSE, pal.danger),
                                    "tentative" => (icon::HELP, pal.dim),
                                    _ => ("  ", pal.dim),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(mark).size(11.0).color(c));
                                    let mut name = a.name.clone().unwrap_or_else(|| a.email.clone());
                                    if a.organizer {
                                        name.push_str("  · Organizer");
                                    }
                                    bidi_text(ui, &name, font(13.0), pal.text, 1);
                                });
                            }
                            if ev.attendees.len() > 12 {
                                ui.label(RichText::new(format!("+{} more", ev.attendees.len() - 12)).color(pal.dim));
                            }
                            // like Google's "Email guests": a new mail to everyone else, about this event
                            if let Some((url, who)) = mail_to_guests(&ev) {
                                if ui.link(RichText::new("✉  Email guests").size(12.5)).on_hover_text("Write to the guests in your mail app").clicked() {
                                    if url.len() > 2000 {
                                        // (longer links don't arrive)
                                        ui.ctx().copy_text(who);
                                        self.notify("Too many guests for one link. Their addresses are copied, so you can paste them.".into());
                                    } else if open::that(url).is_err() {
                                        self.notify("Couldn't open a mail app.".into());
                                    }
                                }
                            }
                        }
                    });
                }
                let desc = strip_html(&ev.description);
                if !desc.is_empty() {
                    let links = find_links(&ev.description);
                    row(ui, icon::TEXT, &mut |ui| {
                        egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                            bidi_text(ui, &desc, font(13.5), pal.text, usize::MAX);
                        });
                        // links in the description, clickable (the text above may hide them)
                        for l in &links {
                            let shown = l.trim_start_matches("https://").trim_start_matches("http://");
                            let shown = if shown.chars().count() > 48 { format!("{}…", shown.chars().take(47).collect::<String>()) } else { shown.to_string() };
                            if ui.link(RichText::new(format!("{}  {shown}", icon::OPEN)).size(12.5)).on_hover_text(l).clicked() {
                                let _ = open_web(l);
                            }
                        }
                    });
                }
                if !ev.attachments.is_empty() {
                    row(ui, icon::ATTACH, &mut |ui| {
                        for a in &ev.attachments {
                            if ui.link(&a.title).on_hover_text(&a.url).clicked() && !a.url.is_empty() {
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
                if !rems.is_empty() {
                    row(ui, icon::BELL, &mut |ui| {
                        for r in &rems {
                            ui.label(describe_reminder(r));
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
                    if let Some(o) = &ev.organizer {
                        if o != &cal.name && o != &cal.id {
                            ui.label(RichText::new(format!("Created by: {o}")).size(12.0).color(pal.dim));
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

                if let Some(status) = ev.self_status() {
                    if !ev.attendees.iter().any(|a| a.is_self && a.organizer) {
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
                }

                if p.confirm_delete {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label("Delete this event?");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let b = Button::new(RichText::new("Delete").color(Color32::WHITE)).fill(pal.danger);
                            if ui.add(b).clicked() {
                                delete = true;
                            }
                            if ui.button("Cancel").clicked() {
                                p.confirm_delete = false;
                            }
                        });
                    });
                }
            });

        if let Some(r) = &resp {
            crate::anim::pop(ctx, "event_popup", r.response.layer_id, r.response.rect, 6.0);
        }
        if let Some(r) = resp {
            let menu_open = egui::Popup::is_any_open(ctx);
            if p.opened != self.frame_nr && r.response.clicked_elsewhere() && self.editor.is_none() && !menu_open {
                keep = false;
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            keep = false;
        }
        if p.confirm_delete && ctx.input(|i| i.key_pressed(Key::Enter)) {
            delete = true;
        }
        if let Some(s) = rsvp {
            self.rsvp(p.key.clone(), s);
        }
        if delete {
            self.request_delete(p.key.clone());
            return;
        }
        if edit {
            self.open_edit(&ev);
            return;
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

    fn scope_ui(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.scope.take() else {
            self.scope_shown = false;
            return;
        };
        // the Enter or Esc that opened the dialog must not also answer it
        let keys = std::mem::replace(&mut self.scope_shown, true);
        let deleting = matches!(d.op, ScopedOp::Delete);
        let task = d.ev.cal_id == crate::tasks::TASKS_CAL;
        let pal = self.pal;
        let mut keep = true;
        let mut ok = false;
        let title = match d.op {
            ScopedOp::Delete if task => "Delete repeating task",
            ScopedOp::Delete => "Delete repeating event",
            _ => "Edit repeating event",
        };
        let shown = egui::Modal::new(Id::unique("scope"))
            .frame(Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(18)).inner_margin(Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(RichText::new(title).size(20.0));
                ui.add_space(10.0);
                if d.allow_this {
                    crate::theme::radio_value(ui, &mut d.choice, Scope::This, if task { "Only this task" } else { "Only this event" });
                }
                crate::theme::radio_value(ui, &mut d.choice, Scope::Following, if task { "This task and future ones" } else { "This event and future events" });
                crate::theme::radio_value(ui, &mut d.choice, Scope::All, if task { "All of them" } else { "All events" });
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
                    let b = Button::new(RichText::new(if deleting { "Delete" } else { "OK" }).color(if deleting { Color32::WHITE } else { pal.on_accent })).fill(if deleting { pal.danger } else { pal.accent }).corner_radius(CornerRadius::same(18)).min_size(vec2(72.0, 34.0));
                    if ui.add(b).clicked() {
                        ok = true;
                    }
                    if ui.add(Button::new("Cancel").frame(false).min_size(vec2(72.0, 34.0))).clicked() {
                        keep = false;
                    }
                });
            });
        crate::anim::pop(ctx, "scope", shown.response.layer_id, shown.response.rect, 10.0);
        if keys && ctx.input(|i| i.key_pressed(Key::Escape)) {
            keep = false;
        }
        if keys && ctx.input(|i| i.key_pressed(Key::Enter)) {
            ok = true;
        }
        if ok {
            let s = d.choice;
            self.run_scoped(d, s);
        } else if keep {
            self.scope = Some(d);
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
                let n = self.settings.labels.len();
                for i in 0..n {
                    ui.horizontal(|ui| {
                        let l = &mut self.settings.labels[i];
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
                        bidi::text_edit(ui, &mut l.name, font(14.0), false, &format!("lbl{i}"), |t| t.desired_width(170.0).hint_text("Label name"));
                        if ui.small_button(icon::DELETE).on_hover_text("Remove label").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    self.settings.labels.remove(i);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Add label", icon::ADD)).clicked() {
                        let used: Vec<String> = self.settings.labels.iter().map(|l| l.color.clone()).collect();
                        let color = EVENT_COLORS.iter().map(|c| c.0.to_string()).find(|c| !used.contains(c)).unwrap_or_else(|| "1".into());
                        self.settings.labels.push(crate::config::Label { name: String::new(), color });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Done").clicked() {
                            keep = false;
                        }
                    });
                });
                if !keep {
                    self.settings.labels.retain(|l| !l.name.trim().is_empty());
                    self.settings.save();
                }
            }
            Modal::Help => {
                ui.set_width(460.0);
                ui.label(RichText::new("Keyboard shortcuts").size(20.0));
                ui.add_space(8.0);
                let rows = [
                    ("T", "Go to today"),
                    ("J / N / →", "Next period"),
                    ("K / P / ←", "Previous period"),
                    ("D  W  M  Y  A  X", "Day, week, month, year, schedule, custom view"),
                    ("G", "Go to date"),
                    ("C", "Create event"),
                    ("E", "Edit the open event"),
                    ("Delete / Backspace", "Delete the open event"),
                    ("/", "Search"),
                    ("R", "Refresh"),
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
                egui::Grid::new("keys").spacing(vec2(24.0, 8.0)).show(ui, |ui| {
                    for (k, d) in rows {
                        ui.label(RichText::new(k).font(bold(13.0)));
                        ui.label(d);
                        ui.end_row();
                    }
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
                ui.label(RichText::new("Go to date").size(18.0));
                ui.add_space(6.0);
                let r = ui.add(TextEdit::singleline(text).hint_text("YYYY-MM-DD").desired_width(f32::INFINITY));
                r.request_focus();
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    let t = text.trim();
                    let parsed = ["%Y-%m-%d", "%d/%m/%Y", "%d.%m.%Y", "%Y/%m/%d"].iter().find_map(|f| NaiveDate::parse_from_str(t, f).ok());
                    if let Some(d) = parsed {
                        self.actions.push(Action::GoDay(d));
                        keep = false;
                    }
                }
                ui.add_space(6.0);
                if let Some(d) = views::mini_month(ui, "goto", month, self.cursor, self.today, self.settings.week_starts_monday, pal, None, true, None) {
                    self.go_to(d);
                    keep = false;
                }
            }
            Modal::NewCal { name } => {
                ui.set_width(340.0);
                ui.label(RichText::new("Create new calendar").size(18.0));
                ui.add_space(8.0);
                ui.add(TextEdit::singleline(name).hint_text("Name").desired_width(f32::INFINITY));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!name.trim().is_empty(), Button::new("Create calendar")).clicked() {
                        let n = name.trim().to_string();
                        let tz = self.calendars.iter().find(|c| c.primary).and_then(|c| c.time_zone.clone());
                        self.spawn(move |api| Msg::CalendarsChanged(api.create_calendar(&n, tz.as_deref()).map(|_| "Calendar created".into())));
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            }
            Modal::Subscribe { id } => {
                ui.set_width(380.0);
                ui.label(RichText::new("Subscribe to calendar").size(18.0));
                ui.label(RichText::new("Enter a calendar ID or a friend's email address. Holiday calendars look like en.usa#holiday@group.v.calendar.google.com").size(12.0).color(pal.dim));
                ui.add_space(8.0);
                ui.add(TextEdit::singleline(id).hint_text("Calendar ID / email").desired_width(f32::INFINITY));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(id.contains('@'), Button::new("Add calendar")).clicked() {
                        let i = id.trim().to_string();
                        self.spawn(move |api| Msg::CalendarsChanged(api.subscribe(&i).map(|_| "Calendar added".into())));
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            }
        });
        crate::anim::pop(ctx, "modal", resp.response.layer_id, resp.response.rect, 10.0);
        // (Esc or a click outside closes an open dropdown first)
        if !resp.any_popup_open && (resp.should_close() || ctx.input(|i| i.key_pressed(Key::Escape))) {
            keep = false;
        }
        if !keep && matches!(m, Modal::Planner) {
            if let Some(p) = &self.planner {
                p.cfg.save();
            }
        }
        if keep {
            self.modal = Some(m);
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, keep: &mut bool) {
        let pal = self.pal;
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
                    self.settings.save();
                    if !self.demo {
                        std::thread::spawn(move || notify::apply(on));
                    }
                }
                ui.label(
                    RichText::new("Arrive even when this window is closed: a tiny background helper (no window, a few MB of RAM) runs in the tray and starts with Windows. Uncheck to turn it off and remove it from startup.")
                        .size(12.0)
                        .color(pal.dim),
                );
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
            self.settings.save();
        }
        if sign_out {
            *keep = false;
            self.sign_out();
        }
    }
}

/// Does a recurring-event change on Google's side.
fn run_series(api: &Api, ev: &Event, op: SeriesOp, scope: Scope, tz: Option<String>) -> Result<Option<Event>, String> {
    let cal = &ev.cal_id;
    let tzr = tz.as_deref();
    if scope == Scope::This {
        return match op {
            SeriesOp::Delete => api.delete(cal, &ev.id).map(|_| None),
            SeriesOp::Times { start, end } => api
                .patch(cal, &ev.id, &json!({ "start": time_json(ev.all_day, &start), "end": time_json(ev.all_day, &end) }))
                .map(Some),
            SeriesOp::Save { mut body, .. } => {
                if let Some(o) = body.as_object_mut() {
                    o.remove("recurrence");
                }
                api.patch(cal, &ev.id, &body).map(Some)
            }
        };
    }
    let sid = ev.recurring_event_id.clone().ok_or("Not a recurring event")?;
    let master = api.get_raw(cal, &sid)?;
    let (m_start, m_all_day) = parse_time_value(&master["start"]).ok_or("Could not read the series")?;
    let orig = ev.orig_start.unwrap_or(ev.start);
    let lines = master_lines(&master);
    let scope = if orig <= m_start { Scope::All } else { scope };
    let (new_start, new_end, all_day) = match &op {
        SeriesOp::Save { start, end, all_day, .. } => (*start, *end, *all_day),
        SeriesOp::Times { start, end } => (*start, *end, ev.all_day),
        SeriesOp::Delete => (ev.start, ev.end, ev.all_day),
    };
    if scope == Scope::All {
        if matches!(op, SeriesOp::Delete) {
            return api.delete(cal, &sid).map(|_| None);
        }
        // shift the series by the same number of days, and use the new time of day
        let shift = new_start.date_naive() - orig.date_naive();
        let ms = local_at(m_start.date_naive() + shift, if all_day { 0 } else { minute_of_day(&new_start) as i64 });
        let me = ms + (new_end - new_start);
        let mut body = match op {
            SeriesOp::Save { body, new_rec, .. } => {
                let mut b = body;
                if let Some(r) = new_rec {
                    b["recurrence"] = json!(r);
                } else if all_day != m_all_day {
                    // UNTIL has to switch between date and date-time form
                    let fixed: Vec<String> = lines
                        .iter()
                        .map(|l| match Rule::parse(l) {
                            Some(r) if l.starts_with("RRULE:") => r.to_rrule(all_day),
                            _ => l.clone(),
                        })
                        .collect();
                    b["recurrence"] = json!(fixed);
                }
                b
            }
            _ => json!({}),
        };
        body["start"] = time_json_tz(all_day, &ms, tzr);
        body["end"] = time_json_tz(all_day, &me, tzr);
        api.patch(cal, &sid, &body)?;
        return Ok(None);
    }

    // This and following: end the old series the day before, start a new one here.
    let truncated = recur::truncate(&lines, orig.date_naive(), m_all_day);
    api.patch(cal, &sid, &json!({ "recurrence": truncated }))?;
    if matches!(op, SeriesOp::Delete) {
        return Ok(None);
    }
    let mut nb = master.clone();
    if let Some(o) = nb.as_object_mut() {
        for k in [
            "id", "iCalUID", "etag", "htmlLink", "created", "updated", "sequence", "recurringEventId",
            "originalStartTime", "hangoutLink", "conferenceData", "creator", "organizer", "kind", "status",
        ] {
            o.remove(k);
        }
    }
    let new_rec = match op {
        SeriesOp::Save { body, new_rec, .. } => {
            if let (Some(dst), Some(src)) = (nb.as_object_mut(), body.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            new_rec
        }
        _ => None,
    };
    nb["start"] = time_json_tz(all_day, &new_start, tzr);
    nb["end"] = time_json_tz(all_day, &new_end, tzr);
    nb["recurrence"] = json!(new_rec.unwrap_or_else(|| recur::without_count(&lines)));
    api.insert(cal, &strip_nulls(nb))?;
    Ok(None)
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

pub fn icon_button(ui: &mut egui::Ui, ic: &str, tip: &str) -> egui::Response {
    ui.add(
        Button::new(RichText::new(ic).size(15.0))
            .frame(false)
            .corner_radius(CornerRadius::same(18))
            .min_size(vec2(36.0, 36.0)),
    )
    .on_hover_text(tip)
}

/// Bidi-correct wrapped text taking the full available width (RTL paragraphs right-aligned).
pub fn bidi_text(ui: &mut egui::Ui, text: &str, f: FontId, color: Color32, max_rows: usize) -> Rect {
    let w = ui.available_width().max(20.0);
    let g = bidi::galley(ui.painter(), text, f, color, w, max_rows);
    let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y), Sense::hover());
    let x = bidi::draw_x(&g, r.left(), r.right());
    let gw = g.size().x;
    ui.painter().galley(pos2(x, r.top()), g, color);
    if x == r.right() { Rect::from_min_max(pos2(r.right() - gw, r.top()), r.max) } else { Rect::from_min_size(r.min, vec2(gw, r.height())) }
}

pub(crate) fn describe_when(ev: &Event, h24: bool) -> String {
    if ev.all_day {
        let (a, b) = (ev.start_date(), ev.last_date());
        if a == b {
            a.format("%A, %B %-d").to_string()
        } else {
            format!("{} – {}", a.format("%B %-d"), b.format("%B %-d, %Y"))
        }
    } else if ev.start.date_naive() == ev.end.date_naive()
        || (ev.end - ev.start <= Duration::hours(24) && minute_of_day(&ev.end) == 0)
    {
        format!("{} · {}", ev.start.format("%A, %B %-d"), fmt_time_range(&ev.start, &ev.end, h24))
    } else {
        format!(
            "{}, {} – {}, {}",
            ev.start.format("%B %-d"),
            fmt_time(&ev.start, h24),
            ev.end.format("%B %-d"),
            fmt_time(&ev.end, h24)
        )
    }
}

impl crate::backend::App for App {
    fn logic(&mut self, _ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        if matches!(self.auth, AuthState::Ready) {
            self.poll_schedule();
        }
        if matches!(self.auth, AuthState::Ready) && self.last_sync.elapsed() > SYNC_EVERY {
            self.refresh();
            self.save_cache();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.frame_nr += 1;
        let today = Local::now().date_naive();
        if today != self.today {
            if self.cursor == self.today {
                self.cursor = today;
            }
            self.today = today;
            self.rebuild_tasks(); // upcoming repeats are shown from today on
        }
        self.pal = theme::pal(ctx.global_style().visuals.dark_mode);
        ctx.request_repaint_after(StdDuration::from_secs(30));
        // Esc while typing only leaves the text box, so a dialog with typed text isn't closed
        // (and the text lost) by one key. A new, still-empty event or task closes right away.
        let guard = self.editor.as_ref().map_or(self.modal.as_ref().is_some_and(|m| !matches!(m, Modal::GoTo { .. })), |e| !e.is_blank()) || (self.editor.is_none() && self.quick_typed());
        if self.was_typing && guard {
            // egui already took the focus away; just keep the key from closing the dialog
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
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

    fn on_close(&mut self, window: Option<config::WindowPlace>) {
        if window.is_some() {
            self.settings.window = window;
        }
        self.settings.save();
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
        if self.busy > 0 && waited < StdDuration::from_secs(600) {
            return Closed::Wait;
        }
        self.save_cache();
        Closed::Exit
    }
}
