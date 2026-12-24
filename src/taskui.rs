//! Google Tasks inside the calendar: tasks shown on their dates, a task popup, task mode in the
//! editor, and scheduled tasks that reach Google Tasks only when their date and time arrive.
//! Also: event attachments (upload to Drive) and the "needs permission" banner.

use crate::api::{self, API_OFF, NEED_SCOPE};
use crate::app::{App, Msg, Popup, bidi_text, icon_button};
use crate::editor::Editor;
use crate::model::*;
use crate::notify;
use crate::tasks::{self, GTask, SchedTask, TASKS_CAL};
use crate::theme::{font, icon};
use crate::views;
use chrono::{Duration, Local, NaiveDate};
use egui::{self, Align, Button, Color32, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, RichText, Sense, Stroke, vec2};
use serde_json::{Value, json};

/// What a task pseudo-event refers to.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskRef {
    /// Already in Google Tasks.
    Google { list: String, id: String },
    /// Waiting to be added (one occurrence of a scheduled task).
    Sched { id: String, date: NaiveDate },
    /// An upcoming repeat of a Google task (Google creates it; shown here only).
    Repeat { list: String, title: String, date: NaiveDate },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskTarget {
    Google { list: String, id: String },
    Sched { id: String },
}

pub fn task_ref(ev_id: &str) -> Option<TaskRef> {
    let mut p = ev_id.splitn(3, '|');
    match (p.next()?, p.next()?, p.next()?) {
        ("t", list, id) => Some(TaskRef::Google { list: list.into(), id: id.into() }),
        ("s", id, d) => Some(TaskRef::Sched { id: id.into(), date: NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()? }),
        ("r", list, rest) => {
            let (d, title) = rest.split_once('|')?;
            Some(TaskRef::Repeat { list: list.into(), title: title.into(), date: NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()? })
        }
        _ => None,
    }
}

/// The "Tasks" entry in the calendar list.
pub fn tasks_calendar() -> Calendar {
    Calendar {
        id: TASKS_CAL.into(),
        name: "Tasks".into(),
        color: [0x1a, 0x73, 0xe8],
        primary: false,
        writable: false,
        selected: true,
        ..Default::default()
    }
}

fn task_event(id: String, title: &str, notes: &str, date: NaiveDate, minute: Option<u32>, done: bool, kind: &str) -> Event {
    let (start, end, all_day) = match minute {
        Some(m) => {
            let s = local_at(date, m as i64);
            (s, s + Duration::minutes(30), false)
        }
        None => (local_midnight(date), local_midnight(date + Duration::days(1)), true),
    };
    let mark = if done { icon::CHECKED } else { icon::CIRCLE };
    let t = if title.trim().is_empty() { "(No title)" } else { title.trim() };
    Event {
        id,
        cal_id: TASKS_CAL.into(),
        title: format!("{mark} {t}"),
        description: notes.into(),
        all_day,
        start,
        end,
        transparent: true,
        event_type: kind.into(),
        ..Default::default()
    }
}

/// Picks a file with the standard Windows "Open" dialog (blocking; call off the UI thread).
fn pick_file(owner: isize) -> Option<std::path::PathBuf> {
    pick_file_with(owner, "Attach a file", "All files\0*.*\0Documents\0*.pdf;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.txt\0Images\0*.png;*.jpg;*.jpeg;*.gif;*.webp\0\0")
}

/// `filter`: pairs of "name\0pattern\0", ending with an extra "\0".
pub fn pick_file_with(owner: isize, title: &str, filter: &str) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner as _;
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

enum TaskAct {
    Toggle,
    Delete,
    Edit { hide: bool, timed: bool },
    AddNow,
    Skip,
}

impl App {
    // ------------------------------------------------------------------ data

    pub fn ensure_tasks_calendar(&mut self) {
        if !self.calendars.iter().any(|c| c.id == TASKS_CAL) {
            self.calendars.push(tasks_calendar());
        }
    }

    /// Rebuilds the Tasks pseudo-calendar from Google tasks + the local schedule.
    pub fn rebuild_tasks(&mut self) {
        self.buckets.retain(|(c, _), _| c != TASKS_CAL);
        let mut evs = vec![];
        let (from, to) = (self.today - Duration::days(62), self.today + Duration::days(400));
        for t in &self.gtasks {
            if let Some(d) = t.due {
                let kind = if t.done { "task_done" } else { "task" };
                let minute = self.task_meta.get(&tasks::series_key(&t.list, &t.title)).and_then(|m| m.minute);
                evs.push(task_event(format!("t|{}|{}", t.list, t.id), &t.title, &t.notes, d, minute, t.done, kind));
            }
        }
        // upcoming repeats of Google tasks, which the Tasks API doesn't return
        for (key, m) in &self.task_meta {
            let (Some(rule), Some(start)) = (m.rrule.as_deref().and_then(crate::recur::Rule::parse), m.start) else { continue };
            let Some((list, title)) = key.split_once('\t') else { continue };
            let instances: Vec<&GTask> = self.gtasks.iter().filter(|t| t.list == list && t.title.trim() == title).collect();
            // only after the latest real one: Google makes each repeat when the previous is due
            let last = instances.iter().filter_map(|t| t.due).max();
            let notes = instances.first().map(|t| t.notes.clone()).unwrap_or_default();
            let lo = last.map_or(from, |l| (l + Duration::days(1)).max(from)).max(self.today);
            for d in rule.occurrences(start, lo, to) {
                evs.push(task_event(format!("r|{list}|{d}|{title}"), title, &notes, d, m.minute, false, "task_repeat"));
            }
        }
        for s in &self.schedule {
            for d in s.pending_between(from, to) {
                evs.push(task_event(format!("s|{}|{d}", s.id), &s.title, &s.notes, d, s.minute, false, "task_sched"));
            }
        }
        for ev in evs {
            for ym in months_between(ev.start_date(), ev.last_date()) {
                self.buckets.entry((TASKS_CAL.to_string(), ym)).or_default().push(ev.clone());
            }
        }
    }

    /// Reloads the local schedule and fetches Google Tasks.
    pub fn refresh_tasks(&mut self) {
        if self.demo {
            return;
        }
        self.schedule = tasks::load_schedule();
        self.task_meta = tasks::load_task_meta();
        self.schedule_checked = std::time::Instant::now();
        self.ensure_tasks_calendar();
        self.rebuild_tasks();
        self.spawn(|api| {
            let r = (|| {
                let lists = api.task_lists()?;
                let mut all = vec![];
                for l in &lists {
                    all.extend(api.tasks(&l.id)?);
                }
                Ok((lists, all))
            })();
            Msg::Tasks(r)
        });
    }

    /// The background helper may have added scheduled tasks: notice it.
    pub fn poll_schedule(&mut self) {
        if self.demo || self.schedule_checked.elapsed().as_secs() < 30 {
            return;
        }
        self.schedule_checked = std::time::Instant::now();
        let now = tasks::load_schedule();
        if now != self.schedule {
            self.refresh_tasks();
        }
    }

    pub fn gtask(&self, list: &str, id: &str) -> Option<GTask> {
        self.gtasks.iter().find(|t| t.list == list && t.id == id).cloned()
    }

    pub fn sched(&self, id: &str) -> Option<SchedTask> {
        self.schedule.iter().find(|t| t.id == id).cloned()
    }

    fn list_name(&self, id: &str) -> String {
        self.task_lists.iter().find(|l| l.id == id).map(|l| l.title.clone()).unwrap_or_else(|| "My Tasks".into())
    }

    pub fn default_task_list(&self) -> String {
        self.settings
            .default_task_list
            .clone()
            .filter(|l| self.task_lists.iter().any(|x| &x.id == l))
            .or_else(|| self.task_lists.first().map(|l| l.id.clone()))
            .unwrap_or_else(|| "@default".into())
    }

    /// Makes sure the background helper runs (it adds scheduled tasks on time).
    pub(crate) fn kick_agent(&self) {
        let on = self.settings.notifications;
        std::thread::spawn(move || notify::apply(on));
    }

    // ------------------------------------------------------------------ actions

    pub fn toggle_task(&mut self, list: String, id: String) {
        if let Some(done) = self.toggle_task_inner(list.clone(), id.clone()) {
            let msg = if done { "Task completed" } else { "Task marked not done" };
            self.notify_undo(msg, crate::app::Undo::TaskToggle { list, id });
        }
    }

    /// Flips a Google task's done state (here and in Google). Returns the new state.
    pub fn toggle_task_inner(&mut self, list: String, id: String) -> Option<bool> {
        let t = self.gtasks.iter_mut().find(|t| t.list == list && t.id == id)?;
        t.done = !t.done;
        let done = t.done;
        self.rebuild_tasks();
        if self.demo {
            return Some(done);
        }
        self.spawn(move |api| {
            let body = if done { json!({ "status": "completed" }) } else { json!({ "status": "needsAction", "completed": Value::Null }) };
            Msg::TaskDone(api.patch_task(&list, &id, &body).map(|_| String::new()))
        });
        Some(done)
    }

    pub fn delete_task(&mut self, r: TaskRef) {
        self.popup = None;
        match r {
            TaskRef::Google { list, id } => {
                let old = self.gtask(&list, &id);
                self.gtasks.retain(|t| !(t.list == list && t.id == id));
                self.rebuild_tasks();
                if let Some(t) = old {
                    self.notify_undo("Task deleted", crate::app::Undo::TaskRestore(t));
                }
                if !self.demo {
                    self.spawn(move |api| Msg::TaskDone(api.delete_task(&list, &id).map(|_| String::new())));
                }
            }
            TaskRef::Sched { id, .. } => {
                let old = self.sched(&id);
                self.change_schedule(|v| v.retain(|t| t.id != id));
                self.rebuild_tasks();
                match old {
                    Some(t) => self.notify_undo("Scheduled task deleted", crate::app::Undo::SchedRestore(t)),
                    None => self.notify("Scheduled task deleted".into()),
                }
            }
            TaskRef::Repeat { list, title, .. } => {
                // only stops showing the repeats here; Google Tasks keeps its own rule
                if let Some(m) = self.task_meta.get_mut(&tasks::series_key(&list, &title)) {
                    m.rrule = None;
                    m.start = None;
                }
                self.task_meta.retain(|_, m| !m.is_empty());
                tasks::save_task_meta(&self.task_meta);
                self.rebuild_tasks();
                self.notify("Upcoming repeats hidden (Google Tasks still repeats it)".into());
            }
        }
    }

    /// Undo of a deleted Google task: adds it again (Google gives it a new id; its remembered
    /// time and repeat are kept by list + title).
    pub fn restore_gtask(&mut self, t: GTask) {
        self.gtasks.push(t.clone());
        self.rebuild_tasks();
        self.notify("Task restored".into());
        if self.demo {
            return;
        }
        self.spawn(move |api| {
            let r = api.insert_task(&t.list, &t.title, &t.notes, t.due).and_then(|g| {
                if t.done {
                    api.patch_task(&g.list, &g.id, &json!({ "status": "completed" }))?;
                }
                Ok("Task restored".to_string())
            });
            Msg::TaskDone(r)
        });
    }

    /// A task chip was dragged: new date, and a new time if it is a timed task.
    pub fn move_task(&mut self, ev: &Event, start: chrono::DateTime<Local>, with_undo: bool) {
        if start == ev.start {
            return; // a resize: tasks have no length
        }
        let date = start.date_naive();
        let minute = if ev.all_day { None } else { Some(minute_of_day(&start)) };
        let new_id = match task_ref(&ev.id) {
            Some(TaskRef::Sched { id, .. }) => format!("s|{id}|{date}"),
            _ => ev.id.clone(),
        };
        if with_undo {
            self.notify_undo("Task moved", crate::app::Undo::TaskMove { key: (TASKS_CAL.into(), new_id), start: ev.start });
        }
        match task_ref(&ev.id) {
            Some(TaskRef::Google { list, id }) => {
                let Some(t) = self.gtasks.iter_mut().find(|t| t.list == list && t.id == id) else { return };
                let date_changed = t.due != Some(date);
                t.due = Some(date);
                let key = tasks::series_key(&list, &t.title);
                let mut m = self.task_meta.remove(&key).unwrap_or_default();
                m.minute = minute;
                if !m.is_empty() {
                    self.task_meta.insert(key, m);
                }
                if !self.demo {
                    tasks::save_task_meta(&self.task_meta);
                }
                self.rebuild_tasks();
                if date_changed && !self.demo {
                    let body = json!({ "due": api::due_json(date) });
                    self.spawn(move |api| Msg::TaskDone(api.patch_task(&list, &id, &body).map(|_| String::new())));
                }
            }
            Some(TaskRef::Sched { id, .. }) => {
                let f = |v: &mut Vec<SchedTask>| {
                    if let Some(t) = v.iter_mut().find(|t| t.id == id) {
                        t.date = date;
                        t.minute = minute;
                    }
                };
                self.change_schedule(f);
                self.rebuild_tasks();
                self.kick_agent();
            }
            _ => {}
        }
    }

    /// Changes the scheduled tasks, here and on disk (only here in demo mode).
    pub fn change_schedule(&mut self, f: impl FnOnce(&mut Vec<SchedTask>)) {
        if self.demo {
            f(&mut self.schedule);
        } else {
            self.schedule = tasks::update_schedule(f);
        }
    }

    /// Deletes one, the following, or all occurrences of a repeating scheduled task.
    pub fn delete_sched(&mut self, ev: &Event, scope: crate::app::Scope) {
        use crate::app::{Scope, Undo};
        let Some(TaskRef::Sched { id, date }) = task_ref(&ev.id) else { return };
        let Some(old) = self.sched(&id) else { return };
        let left = match scope {
            Scope::This => {
                let mut t = old.clone();
                t.skip.push(date);
                Some(t)
            }
            Scope::Following => old.clone().ending_before(date),
            Scope::All => None,
        };
        self.change_schedule(move |v| {
            v.retain(|t| t.id != id);
            v.extend(left);
        });
        self.rebuild_tasks();
        self.notify_undo(if scope == Scope::This { "Task deleted" } else { "Tasks deleted" }, Undo::SchedRestore(old));
    }

    fn skip_occurrence(&mut self, id: String, date: NaiveDate) {
        self.change_schedule(|v| {
            if let Some(t) = v.iter_mut().find(|t| t.id == id) {
                t.skip.push(date);
            }
        });
        self.rebuild_tasks();
        self.notify("Skipped this one".into());
    }

    /// Adds one scheduled occurrence to Google Tasks right away.
    fn add_now(&mut self, id: String, date: NaiveDate) {
        let Some(t) = self.sched(&id) else { return };
        let list = if t.list.is_empty() { self.default_task_list() } else { t.list.clone() };
        self.spawn(move |api| {
            let r = api.insert_task(&list, &t.title, &t.notes, Some(date)).map(|g| {
                tasks::set_task_time(&g.list, &g.title, t.minute);
                tasks::update_schedule(|v| {
                    if t.rrule.is_some() {
                        if let Some(x) = v.iter_mut().find(|x| x.id == t.id) {
                            x.skip.push(date);
                        }
                    } else {
                        v.retain(|x| x.id != t.id);
                    }
                });
                "Added to Google Tasks".to_string()
            });
            Msg::TaskDone(r)
        });
    }

    // ------------------------------------------------------------------ editor

    /// `hide`: take a Google task out of Google Tasks until its time. `timed`: start with a time.
    pub fn open_task_editor(&mut self, ev: &Event, hide: bool, timed: bool) {
        let Some(mut r) = task_ref(&ev.id) else { return };
        if let TaskRef::Repeat { list, title, .. } = &r {
            // edit the series through its latest instance
            let Some(t) = self.gtasks.iter().filter(|t| &t.list == list && t.title.trim() == title).max_by_key(|t| t.due) else { return };
            r = TaskRef::Google { list: t.list.clone(), id: t.id.clone() };
        }
        let cal = self.default_cal().unwrap_or_default();
        let now = Local::now();
        let mut e = self.blank_editor(cal, now, now, true);
        e.task = true;
        e.key = Some(ev.key());
        match r {
            TaskRef::Google { list, id } => {
                let Some(t) = self.gtask(&list, &id) else { return };
                e.title = t.title.clone();
                e.description = t.notes;
                e.sd = t.due.unwrap_or(self.today);
                let meta = self.task_meta.get(&tasks::series_key(&list, &t.title)).cloned().unwrap_or_default();
                let known = meta.minute;
                e.all_day = known.is_none() && !hide && !timed;
                e.sm = known.unwrap_or(9 * 60);
                e.rule = meta.rrule.as_deref().and_then(crate::recur::Rule::parse);
                e.orig_rule = e.rule.clone();
                e.custom = e.rule.as_ref().is_some_and(|r| !crate::recur::presets(e.sd).contains(r));
                e.task_hide = hide;
                e.task_list = list.clone();
                e.task_target = Some(TaskTarget::Google { list, id });
            }
            TaskRef::Repeat { .. } => return,
            TaskRef::Sched { id, .. } => {
                let Some(t) = self.sched(&id) else { return };
                e.title = t.title.clone();
                e.description = t.notes.clone();
                e.sd = t.date;
                e.all_day = t.minute.is_none();
                e.sm = t.minute.unwrap_or(9 * 60);
                e.rule = t.rule();
                e.orig_rule = e.rule.clone();
                e.custom = e.rule.as_ref().is_some_and(|r| !crate::recur::presets(t.date).contains(r));
                e.task_list = if t.list.is_empty() { self.default_task_list() } else { t.list };
                e.task_target = Some(TaskTarget::Sched { id });
            }
        }
        e.ed = e.sd;
        e.picker_month = month_start(ym_of(e.sd));
        if hide {
            e.error = None;
            e.first_frame = false;
        }
        self.popup = None;
        self.editor = Some(e);
    }

    /// "Convert to task": a task editor filled in from the event (title, notes, date, time and,
    /// for a repeating event, the same repeat). Saving it can remove the event.
    pub fn open_convert_to_task(&mut self, ev: &Event) {
        if ev.cal_id == tasks::TASKS_CAL {
            return;
        }
        let now = Local::now();
        let cal = self.default_cal().unwrap_or_default();
        let mut e = self.blank_editor(cal, now, now, true);
        e.task = true;
        e.title = ev.title.trim().to_string();
        let mut notes = strip_html(&ev.description).trim().to_string();
        if !ev.location.trim().is_empty() {
            let loc = format!("Location: {}", ev.location.trim());
            notes = if notes.is_empty() { loc } else { format!("{loc}\n\n{notes}") };
        }
        e.description = notes;
        e.sd = ev.start_date();
        e.ed = e.sd;
        e.all_day = ev.all_day;
        e.sm = if ev.all_day { 9 * 60 } else { minute_of_day(&ev.start) };
        e.picker_month = month_start(ym_of(e.sd));
        e.convert_remove = self.writable(ev);
        e.convert_from = Some(ev.clone());
        if let Some(sid) = &ev.recurring_event_id {
            let mk = (ev.cal_id.clone(), sid.clone());
            if let Some(m) = self.masters.get(&mk).cloned() {
                crate::editor::fill_rule_for_task(&mut e, &m);
            } else {
                e.rule_loading = true;
                self.fetch_master(mk);
            }
        }
        self.popup = None;
        self.editor = Some(e);
    }

    /// Sidebar list of open Google tasks that have no date (they can't appear in the calendar).
    /// Tick one to complete it; click it to open it and give it a date.
    pub fn undated_tasks_ui(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let mut undated: Vec<GTask> = self.gtasks.iter().filter(|t| t.due.is_none() && !t.done && !t.title.trim().is_empty()).cloned().collect();
        if undated.is_empty() {
            return;
        }
        undated.sort_by_key(|t| t.title.to_lowercase());
        let mut toggle = None;
        let mut open = None;
        ui.add_space(4.0);
        egui::CollapsingHeader::new(RichText::new(format!("No date ({})", undated.len())).font(crate::theme::bold(14.0)).color(pal.text))
            .id_salt("undated_tasks")
            .default_open(true)
            .show(ui, |ui| {
                const SHOW: usize = 30;
                for t in undated.iter().take(SHOW) {
                    ui.horizontal(|ui| {
                        let tick = ui.add(egui::Label::new(RichText::new(icon::CIRCLE).size(14.0).color(pal.dim)).sense(Sense::click()));
                        if tick.on_hover_text("Mark completed").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            toggle = Some((t.list.clone(), t.id.clone()));
                        }
                        let r = bidi_text(ui, &t.title, font(13.0), pal.text, 1);
                        let resp = ui.interact(r, Id::unique(("undated", &t.list, &t.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        let tip = if t.notes.trim().is_empty() { "Open (give it a date)".to_string() } else { format!("{}\n\nClick to open and give it a date", t.notes.trim()) };
                        if resp.on_hover_text(tip).clicked() {
                            open = Some((t.list.clone(), t.id.clone()));
                        }
                    });
                }
                if undated.len() > SHOW {
                    ui.label(RichText::new(format!("+{} more in Google Tasks", undated.len() - SHOW)).size(12.0).color(pal.dim));
                }
            });
        if let Some((list, id)) = toggle {
            self.toggle_task(list, id);
        }
        if let Some((list, id)) = open {
            let ev = Event { id: format!("t|{list}|{id}"), cal_id: TASKS_CAL.into(), ..Default::default() };
            self.open_task_editor(&ev, false, false);
        }
    }

    /// When a task will reach Google Tasks, as shown in the editor.
    fn task_when_text(&self, ed: &Editor) -> String {
        let at = local_at(ed.sd, if ed.all_day { 0 } else { ed.sm as i64 });
        let h24 = self.settings.use_24h;
        let google = matches!(ed.task_target, Some(TaskTarget::Google { .. }));
        if google && ed.rule.is_some() {
            return "Google Tasks repeats it on its own; it just doesn't tell other apps. Set the same repeat as in Google and the upcoming ones show here.".into();
        }
        if google && ed.rule.is_none() && !(ed.task_hide && at > Local::now()) {
            return if ed.all_day {
                "Already in Google Tasks.".into()
            } else {
                "Already in Google Tasks. Google only shares a task's date with other apps, so this time is remembered here.".into()
            };
        }
        if ed.rule.is_none() && at <= Local::now() {
            return "Will be added to Google Tasks now.".into();
        }
        let time = if ed.all_day { "the start of the day".to_string() } else { fmt_minutes(ed.sm, h24) };
        if ed.rule.is_some() {
            format!("Each one appears in Google Tasks on its day at {time}, not before.")
        } else {
            format!("Appears in Google Tasks on {} at {time}, not before.", ed.sd.format("%a, %b %-d"))
        }
    }

    pub fn task_main(&mut self, ui: &mut egui::Ui, ed: &mut Editor, h24: bool, monday: bool) {
        let pal = self.pal;
        let ic = |ui: &mut egui::Ui, s: &str| {
            ui.add_sized([24.0, 22.0], egui::Label::new(RichText::new(s).size(16.0).color(pal.dim)));
        };
        if let Some(ev) = &ed.convert_from {
            ui.horizontal(|ui| {
                ic(ui, icon::TASK);
                if self.writable(ev) {
                    let what = if ev.recurring() { "Remove the event (this and following) from the calendar" } else { "Remove the event from the calendar" };
                    crate::theme::check(ui, &mut ed.convert_remove, what);
                } else {
                    ui.label(RichText::new("The event stays in its calendar (you can't change it).").size(12.5).color(pal.dim));
                }
            });
            if ed.rule_loading {
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(RichText::new("Loading how the event repeats…").size(12.5).color(pal.dim));
                });
            }
        }
        ui.horizontal_wrapped(|ui| {
            ic(ui, icon::CLOCK);
            if ui.selectable_label(ed.picker == 1, ed.sd.format("%a, %b %-d, %Y").to_string()).clicked() {
                ed.picker = if ed.picker == 1 { 0 } else { 1 };
                ed.picker_month = month_start(ym_of(ed.sd));
            }
            if !ed.all_day {
                crate::editor::time_combo(ui, "task_t", &mut ed.sm, None, h24);
            }
            ui.add_space(8.0);
            let mut timed = !ed.all_day;
            if crate::theme::check(ui, &mut timed, "At a time").changed() {
                ed.all_day = !timed;
            }
        });
        if ed.picker == 1 {
            ui.horizontal(|ui| {
                ui.add_space(30.0);
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    if let Some(d) = views::mini_month(ui, "task_ed", &mut ed.picker_month, ed.sd, self.today, monday, pal, None, true, None) {
                        ed.sd = d;
                        ed.ed = d;
                        ed.picker = 0;
                    }
                });
            });
        }
        ui.horizontal(|ui| {
            ui.add_space(30.0);
            self.repeat_combo(ui, ed);
        });
        if ed.custom && ed.rule.is_some() {
            self.custom_rule(ui, ed, monday);
        }
        let future = local_at(ed.sd, if ed.all_day { 0 } else { ed.sm as i64 }) > Local::now();
        if matches!(ed.task_target, Some(TaskTarget::Google { .. })) && ed.rule.is_none() && future {
            ui.horizontal(|ui| {
                ui.add_space(30.0);
                crate::theme::check(ui, &mut ed.task_hide, "Hide from Google Tasks until then");
            });
        }
        ui.horizontal(|ui| {
            ui.add_space(30.0);
            ui.label(RichText::new(self.task_when_text(ed)).size(12.5).color(pal.accent));
        });
        ui.horizontal(|ui| {
            ic(ui, icon::TASK);
            let lists = self.task_lists.clone();
            let name = self.list_name(&ed.task_list);
            ComboBox::from_id_salt("task_list").selected_text(name).width(220.0).show_ui(ui, |ui| {
                if lists.is_empty() {
                    ui.selectable_value(&mut ed.task_list, "@default".to_string(), "My Tasks");
                }
                for l in &lists {
                    ui.selectable_value(&mut ed.task_list, l.id.clone(), &l.title);
                }
            });
        });
        ui.horizontal_top(|ui| {
            ic(ui, icon::TEXT);
            crate::bidi::text_edit(ui, &mut ed.description, font(14.0), true, "task_notes", |t| {
                t.hint_text("Add description").desired_rows(4).desired_width(f32::INFINITY)
            });
        });
    }

    pub fn save_task(&mut self, ed: &mut Editor) -> bool {
        let title = ed.title.trim().to_string();
        if title.is_empty() {
            ed.error = Some("Add a title for the task.".into());
            return false;
        }
        if let Some(r) = &ed.rule {
            if r.freq == crate::recur::Freq::Weekly && r.byday.is_empty() {
                ed.error = Some("Pick at least one day of the week to repeat on.".into());
                return false;
            }
        }
        if self.demo {
            return true;
        }
        let minute = (!ed.all_day).then_some(ed.sm);
        let rrule = ed.rule.as_ref().map(|r| r.to_rrule(true));
        let at = local_at(ed.sd, minute.unwrap_or(0) as i64);
        let notes = ed.description.clone();
        let list = ed.task_list.clone();
        let (date, h24) = (ed.sd, self.settings.use_24h);
        self.settings.default_task_list = Some(list.clone());
        self.settings.save();

        let google = matches!(ed.task_target, Some(TaskTarget::Google { .. }));
        let hide = google && ed.task_hide && rrule.is_none() && at > Local::now();
        if hide || (!google && (rrule.is_some() || at > Local::now())) {
            // keep it local until its time comes
            let sid = match &ed.task_target {
                Some(TaskTarget::Sched { id }) => id.clone(),
                _ => tasks::new_id(),
            };
            let repeating = rrule.is_some();
            let skip_extra = if repeating { ed.task_skip.clone() } else { vec![] };
            let (t2, n2, l2, r2, s2) = (title.clone(), notes.clone(), list.clone(), rrule.clone(), sid.clone());
            self.schedule = tasks::update_schedule(move |v| {
                let prev = v.iter().find(|t| t.id == s2).cloned();
                v.retain(|t| t.id != s2);
                v.push(SchedTask {
                    id: s2,
                    list: l2,
                    title: t2,
                    notes: n2,
                    date,
                    minute,
                    rrule: r2,
                    last_created: if repeating { prev.as_ref().and_then(|p| p.last_created) } else { None },
                    skip: {
                        let mut s = prev.map(|p| p.skip).unwrap_or_default();
                        s.extend(skip_extra.iter().copied().filter(|d| *d >= date));
                        s.sort();
                        s.dedup();
                        s
                    },
                });
            });
            if let Some(TaskTarget::Google { list, id }) = ed.task_target.clone() {
                self.gtasks.retain(|t| !(t.list == list && t.id == id));
                self.spawn(move |api| Msg::TaskDone(api.delete_task(&list, &id).map(|_| String::new())));
            }
            self.rebuild_tasks();
            self.kick_agent();
            let when = if minute.is_some() { format!("{} {}", date.format("%b %-d"), fmt_minutes(ed.sm, h24)) } else { date.format("%b %-d").to_string() };
            self.notify(if repeating { "Repeating task saved".into() } else { format!("Task will appear in Google Tasks on {when}") });
            return true;
        }

        // its time has come already: straight to Google Tasks
        match ed.task_target.clone() {
            Some(TaskTarget::Google { list: old, id }) if old == list => {
                let old_title = self.gtask(&old, &id).map(|t| t.title).unwrap_or_default();
                if let Some(t) = self.gtasks.iter_mut().find(|t| t.list == old && t.id == id) {
                    t.title = title.clone();
                    t.notes = notes.clone();
                    t.due = Some(date);
                }
                // the old name's time/repeat moves to the new name
                let meta = tasks::TaskMeta { minute, rrule: rrule.clone(), start: rrule.as_ref().map(|_| date) };
                self.task_meta.remove(&tasks::series_key(&old, &old_title));
                if !meta.is_empty() {
                    self.task_meta.insert(tasks::series_key(&old, &title), meta);
                }
                tasks::save_task_meta(&self.task_meta);
                let body = json!({ "title": title, "notes": notes, "due": api::due_json(date) });
                self.spawn(move |api| Msg::TaskDone(api.patch_task(&old, &id, &body).map(|_| "Task saved".into())));
            }
            target => {
                if let Some(TaskTarget::Sched { id }) = &target {
                    let id = id.clone();
                    self.change_schedule(|v| v.retain(|t| t.id != id));
                }
                self.spawn(move |api| {
                    let r = api.insert_task(&list, &title, &notes, Some(date)).and_then(|g| {
                        tasks::set_task_time(&g.list, &g.title, minute);
                        if let Some(TaskTarget::Google { list, id }) = &target {
                            api.delete_task(list, id)?;
                        }
                        Ok("Task added to Google Tasks".to_string())
                    });
                    Msg::TaskDone(r)
                });
            }
        }
        self.rebuild_tasks();
        true
    }

    // ------------------------------------------------------------------ popup

    pub fn task_popup(&mut self, ctx: &egui::Context, mut p: Popup, ev: Event) {
        let Some(r) = task_ref(&ev.id) else { return };
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let color = self.ev_color(&ev);
        let (title, notes, done, list, link, sched) = match &r {
            TaskRef::Repeat { list, title, .. } => {
                let notes = self.gtasks.iter().find(|t| &t.list == list && t.title.trim() == title).map(|t| t.notes.clone()).unwrap_or_default();
                (title.clone(), notes, false, list.clone(), None, None)
            }
            TaskRef::Google { list, id } => {
                let Some(t) = self.gtask(list, id) else { return };
                (t.title, t.notes, t.done, t.list, t.link, None)
            }
            TaskRef::Sched { id, .. } => {
                let Some(t) = self.sched(id) else { return };
                (t.title.clone(), t.notes.clone(), false, t.list.clone(), None, Some(t))
            }
        };
        let w = 380.0;
        let screen = ctx.content_rect();
        let mut pos = egui::pos2(p.anchor.right() + 10.0, p.anchor.top());
        if pos.x + w > screen.right() - 10.0 {
            pos.x = p.anchor.left() - w - 10.0;
        }
        if pos.x < 10.0 {
            pos.x = (screen.center().x - w / 2.0).max(10.0);
        }
        pos.y = pos.y.clamp(10.0, (screen.bottom() - 300.0).max(10.0));
        let mut keep = true;
        let mut act: Option<TaskAct> = None;

        let resp = egui::Window::new("task")
            .id(Id::unique("task_popup"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos)
            .constrain(true)
            .frame(
                Frame::popup(&ctx.global_style())
                    .fill(pal.bg)
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin { left: 10, right: 16, top: 8, bottom: 16 }),
            )
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.allocate_ui_with_layout(vec2(w, 36.0), Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::CLOSE, "Close").clicked() {
                        keep = false;
                    }
                    if icon_button(ui, icon::DELETE, "Delete task (Del)").clicked() {
                        if sched.as_ref().is_some_and(|s| s.rrule.is_some()) {
                            act = Some(TaskAct::Delete); // asks which ones
                        } else {
                            p.confirm_delete = true;
                        }
                    }
                    if icon_button(ui, icon::EDIT, "Edit task (E)").clicked() {
                        act = Some(TaskAct::Edit { hide: false, timed: false });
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
                    let (rr, _) = ui.allocate_exact_size(vec2(40.0, 28.0), Sense::hover());
                    ui.painter().text(rr.center(), egui::Align2::CENTER_CENTER, if done { icon::CHECKED } else { icon::CIRCLE }, font(17.0), color);
                    ui.vertical(|ui| {
                        let t = if title.trim().is_empty() { "(No title)" } else { title.as_str() };
                        let tr = bidi_text(ui, t, font(21.0), pal.text, 4);
                        if done {
                            ui.painter().hline(tr.x_range(), tr.center().y, Stroke::new(1.5, pal.text));
                        }
                        let when = match (&r, &sched) {
                            (TaskRef::Sched { date, .. }, Some(s)) => match s.minute {
                                Some(m) => format!("{} · {}", date.format("%A, %B %-d"), fmt_minutes(m, h24)),
                                None => date.format("%A, %B %-d").to_string(),
                            },
                            _ if !ev.all_day => format!("{} · {}", ev.start.format("%A, %B %-d"), fmt_minutes(minute_of_day(&ev.start), h24)),
                            _ => ev.start.format("%A, %B %-d").to_string(),
                        };
                        ui.label(RichText::new(when).color(pal.dim));
                        if let Some(rule) = sched.as_ref().and_then(|s| s.rule()) {
                            let d = sched.as_ref().map(|s| s.date).unwrap_or(self.today);
                            ui.label(RichText::new(format!("{}  {}", icon::REPEAT, rule.describe(d))).size(12.5).color(pal.dim));
                        }
                    });
                });
                ui.add_space(8.0);
                if let TaskRef::Repeat { list, title, .. } = &r {
                    if let Some(rule) = self.task_meta.get(&tasks::series_key(list, title)).and_then(|m| Some((m.rrule.as_deref().and_then(crate::recur::Rule::parse)?, m.start?))) {
                        row(ui, icon::REPEAT, &mut |ui| {
                            ui.label(rule.0.describe(rule.1));
                            ui.label(RichText::new("Upcoming repeat. Google Tasks adds it itself when its turn comes; it's shown here because Google doesn't share upcoming repeats with other apps.").size(12.5).color(pal.dim));
                        });
                    }
                }
                if let (TaskRef::Sched { date, .. }, Some(s)) = (&r, &sched) {
                    row(ui, icon::CLOCK, &mut |ui| {
                        let at = s.at(*date);
                        let t = if s.minute.is_some() { fmt_minutes(minute_of_day(&at), h24) } else { "the start of the day".into() };
                        ui.label(RichText::new(format!("Not in Google Tasks yet. It will appear on {} at {t}.", date.format("%b %-d"))).color(pal.text));
                        ui.horizontal(|ui| {
                            if ui.button("Add to Google Tasks now").clicked() {
                                act = Some(TaskAct::AddNow);
                            }
                            if s.rrule.is_some() && ui.button("Skip this one").clicked() {
                                act = Some(TaskAct::Skip);
                            }
                        });
                    });
                }
                if !notes.trim().is_empty() {
                    row(ui, icon::TEXT, &mut |ui| {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            bidi_text(ui, &notes, font(13.5), pal.text, usize::MAX);
                        });
                    });
                }
                row(ui, icon::TASK, &mut |ui| {
                    let name = if list.is_empty() { self.list_name(&self.default_task_list()) } else { self.list_name(&list) };
                    bidi_text(ui, &name, font(14.0), pal.text, 1);
                });
                if let TaskRef::Google { .. } = &r {
                    if ev.all_day && !done {
                        row(ui, icon::CLOCK, &mut |ui| {
                            ui.label(RichText::new("No time here: Google shares only the date of a task with other apps.").size(12.5).color(pal.dim));
                            if ui.button("Set the time…").clicked() {
                                act = Some(TaskAct::Edit { hide: false, timed: true });
                            }
                        });
                    }
                    let future = ev.start_date() > self.today && !done;
                    if future {
                        row(ui, icon::LOCK, &mut |ui| {
                            ui.label(RichText::new("Already visible in Google Tasks.").size(12.5).color(pal.dim));
                            if ui.button("Hide it until its date and time…").clicked() {
                                act = Some(TaskAct::Edit { hide: true, timed: true });
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        let label = if done { "Mark uncompleted" } else { "Mark completed" };
                        let b = Button::new(RichText::new(label).color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16));
                        if ui.add(b).clicked() {
                            act = Some(TaskAct::Toggle);
                        }
                        if let Some(l) = &link {
                            if ui.button("Open in Google Tasks").clicked() {
                                let _ = crate::model::open_web(l);
                            }
                        }
                    });
                }
                if p.confirm_delete {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        let what = if matches!(r, TaskRef::Repeat { .. }) {
                            "Stop showing the upcoming repeats here?"
                        } else {
                            "Delete this task?"
                        };
                        ui.label(what);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let b = Button::new(RichText::new("Delete").color(Color32::WHITE)).fill(pal.danger);
                            if ui.add(b).clicked() {
                                act = Some(TaskAct::Delete);
                            }
                            if ui.button("Cancel").clicked() {
                                p.confirm_delete = false;
                            }
                        });
                    });
                }
            });
        if let Some(rr) = &resp {
            crate::anim::pop(ctx, "event_popup", rr.response.layer_id, rr.response.rect, 6.0);
        }
        if let Some(rr) = resp {
            let menu_open = egui::Popup::is_any_open(ctx);
            if p.opened != self.frame_nr && rr.response.clicked_elsewhere() && self.editor.is_none() && !menu_open {
                keep = false;
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            keep = false;
        }
        if p.confirm_delete && ctx.input(|i| i.key_pressed(Key::Enter)) {
            act = Some(TaskAct::Delete);
        }
        match act {
            Some(TaskAct::Toggle) => {
                if let TaskRef::Google { list, id } = r {
                    self.toggle_task(list, id);
                }
            }
            Some(TaskAct::Delete) => return self.request_delete(ev.key()),
            Some(TaskAct::Edit { hide, timed }) => return self.open_task_editor(&ev, hide, timed),
            Some(TaskAct::AddNow) => {
                if let TaskRef::Sched { id, date } = r {
                    self.add_now(id, date);
                }
                keep = false;
            }
            Some(TaskAct::Skip) => {
                if let TaskRef::Sched { id, date } = r {
                    self.skip_occurrence(id, date);
                }
                keep = false;
            }
            None => {}
        }
        if keep && self.editor.is_none() {
            self.popup = Some(p);
        }
    }

    /// Right-click menu for a task.
    pub fn task_menu(&mut self, ui: &mut egui::Ui, ev: &Event) {
        ui.set_min_width(220.0);
        let Some(r) = task_ref(&ev.id) else { return };
        if ui.button(format!("{}   Edit", icon::EDIT)).clicked() {
            self.open_task_editor(ev, false, false);
            ui.close();
        }
        if let TaskRef::Google { list, id } = &r {
            let done = self.gtask(list, id).is_some_and(|t| t.done);
            if ui.button(format!("{}   {}", icon::CHECKED, if done { "Mark uncompleted" } else { "Mark completed" })).clicked() {
                self.toggle_task(list.clone(), id.clone());
                ui.close();
            }
        }
        if let TaskRef::Sched { id, date } = &r {
            if ui.button(format!("{}   Add to Google Tasks now", icon::UPLOAD)).clicked() {
                self.add_now(id.clone(), *date);
                ui.close();
            }
        }
        if ui.button(format!("{}   Delete", icon::DELETE)).clicked() {
            self.actions.push(crate::app::Action::Delete(ev.key()));
            ui.close();
        }
    }

    // ------------------------------------------------------------------ attachments

    pub fn attach_file(&mut self) {
        let owner = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as isize;
        if let Some(ed) = self.editor.as_mut() {
            ed.uploading += 1;
        }
        self.spawn(move |api| match pick_file(owner) {
            None => Msg::Uploaded(Ok(None)),
            Some(path) => Msg::Uploaded(api.upload_to_drive(&path).map(Some)),
        });
    }

    pub fn attachments_ui(&mut self, ui: &mut egui::Ui, ed: &mut Editor) {
        let pal = self.pal;
        ui.horizontal_top(|ui| {
            ui.add_sized([24.0, 22.0], egui::Label::new(RichText::new(icon::ATTACH).size(16.0).color(pal.dim)));
            ui.vertical(|ui| {
                let mut remove = None;
                for (i, a) in ed.attachments.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.link(&a.title).on_hover_text("Open").clicked() && !a.url.is_empty() {
                            let _ = crate::model::open_web(&a.url);
                        }
                        if ui.small_button(icon::CLOSE).on_hover_text("Remove attachment").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    ed.attachments.remove(i);
                }
                ui.horizontal(|ui| {
                    // the file dialog is opened from App, which needs the editor back in place
                    if ui.add_enabled(ed.uploading == 0, Button::new("Add attachment").corner_radius(CornerRadius::same(16))).on_hover_text("Uploads the file to your Google Drive").clicked() {
                        ed.want_attach = true;
                    }
                    if ed.uploading > 0 {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(RichText::new("Uploading to Google Drive…").size(12.5).color(pal.dim));
                    }
                });
            });
        });
    }

    // ------------------------------------------------------------------ permission banner

    pub fn notice_ui(&mut self, ctx: &egui::Context) {
        let Some(n) = self.api_notice.clone() else { return };
        let pal = self.pal;
        let (text, button, url) = if n == NEED_SCOPE {
            (n.clone(), "Reconnect", None)
        } else {
            let msg = n.trim_start_matches(API_OFF).to_string();
            let url = msg.split_whitespace().find(|w| w.starts_with("https://")).map(|u| u.trim_end_matches(['.', ',', ')']).to_string());
            let api = if msg.contains("tasks") { "Google Tasks API" } else if msg.contains("drive") { "Google Drive API" } else { "A Google API" };
            (format!("{api} is turned off in your Google Cloud project. Enable it, wait a minute, then Retry."), "Enable it", url)
        };
        egui::Area::new(Id::unique("api_notice")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, 64.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_max_width(560.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::TASK).size(18.0).color(pal.accent));
                    ui.label(RichText::new(text).color(pal.text));
                });
                ui.horizontal(|ui| {
                    let b = Button::new(RichText::new(button).color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16));
                    if ui.add(b).clicked() {
                        match &url {
                            Some(u) => {
                                let _ = crate::model::open_web(u);
                            }
                            None => {
                                self.api_notice = None;
                                self.start_sign_in();
                            }
                        }
                    }
                    if url.is_some() && ui.button("Retry").clicked() {
                        self.api_notice = None;
                        self.refresh();
                    }
                    if ui.button("Not now").clicked() {
                        self.api_notice = None;
                        self.notice_dismissed = true;
                    }
                });
            });
        });
    }
}
