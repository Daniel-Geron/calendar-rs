//! Google Tasks inside the calendar: tasks shown on their dates, a task popup, task mode in the
//! editor, and scheduled tasks that reach Google Tasks only when their date and time arrive.
//! Also: the "needs permission" banner.

use crate::api::{API_OFF, NEED_SCOPE, api_name, can_wait};
use crate::app::{ANY_SCOPE, App, Msg, Popup, Scope, ScopeDialog, Undo, bidi_text, bidi_text_fmt, card_pos, icon_button, links_ui, struck};
use crate::edits::Edit;
use crate::editor::Editor;
use crate::inputs::time_box;
use crate::model::*;
use crate::notify;
use crate::recur::{self, Freq};
use crate::tasks::{self, Ask, GTask, MetaChange, SchedTask, TASKS_CAL, Task, TaskIds, TaskJob, TaskList, TaskMeta};
use crate::theme::{font, icon};
use crate::views;
use chrono::{DateTime, Duration, Local, NaiveDate};
use egui::{self, Align, Button, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, RichText, Sense, TextFormat, vec2};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// `event_type` of a task that's done.
pub const DONE: &str = "task_done";

/// The "Tasks" entry in the calendar list.
fn tasks_calendar(color: Option<[u8; 3]>) -> Calendar {
    Calendar { id: TASKS_CAL.into(), name: "Tasks".into(), color: color.unwrap_or([0x1a, 0x73, 0xe8]), selected: true, ..Default::default() }
}

/// A task as an event, for the views to draw.
fn task_event(id: String, title: &str, notes: &str, date: NaiveDate, minute: Option<u32>, kind: &str) -> Event {
    let (start, end) = match minute {
        Some(m) => (local_at(date, m as i64), local_at(date, m as i64) + Duration::minutes(30)),
        None => (local_midnight(date), local_midnight(date + Duration::days(1))),
    };
    Event { id, cal_id: TASKS_CAL.into(), title: title.trim().into(), description: notes.into(), all_day: minute.is_none(), start, end, transparent: true, event_type: kind.into(), ..Default::default() }
}

/// All tasks that have a date, as events: those in Google Tasks, and `from` one day `to` another the
/// repeats that aren't there yet and those that wait here for their time.
pub fn task_events(gtasks: &[GTask], metas: &tasks::Metas, schedule: &[SchedTask], today: NaiveDate, (from, to): (NaiveDate, NaiveDate)) -> Vec<Event> {
    let mut evs = vec![];
    for t in gtasks {
        if let Some(d) = t.due {
            let minute = tasks::meta_of(metas, t).minute;
            evs.push(task_event(format!("t|{}|{}", t.list, t.id), &t.title, &t.notes, d, minute, if t.done { DONE } else { "task" }));
        }
    }
    // upcoming repeats of Google tasks, which the Tasks API doesn't return
    for (key, m) in metas {
        let (Some((rule, start)), Some((list, title))) = (m.rule(), key.split_once('\t')) else { continue };
        // only after the latest real one: Google makes each repeat when the previous is due
        let last = gtasks.iter().filter(|t| t.list == list && t.title.trim() == title).max_by_key(|t| (t.due, &t.notes));
        let notes = last.map(|t| t.notes.clone()).unwrap_or_default();
        let lo = last.and_then(|t| t.due).map_or(from, |l| (l + Duration::days(1)).max(from)).max(today);
        for d in rule.occurrences(start, lo, to) {
            evs.push(task_event(format!("r|{list}|{d}|{title}"), title, &notes, d, m.minute, "task_repeat"));
        }
    }
    for s in schedule {
        for d in s.pending_between(from, to) {
            evs.push(task_event(format!("s|{}|{d}", s.id), &s.title, &s.notes, d, s.minute, "task_sched"));
        }
    }
    evs
}

enum TaskAct {
    Toggle,
    Delete,
    Edit { hide: bool, timed: bool },
    AddNow,
    Skip,
    Today,
    Duplicate,
}

impl App {
    // ------------------------------------------------------------------ data

    pub fn ensure_tasks_calendar(&mut self) {
        let c = tasks_calendar(self.settings.tasks_color);
        match self.calendars.iter_mut().find(|c| c.id == TASKS_CAL) {
            Some(x) => *x = c,
            None => self.calendars.push(c),
        }
    }

    /// Rebuilds the Tasks pseudo-calendar from Google tasks + the local schedule.
    pub fn rebuild_tasks(&mut self) {
        self.buckets.retain(|(c, _), _| c != TASKS_CAL);
        let days = (self.today - Duration::days(62), self.today + Duration::days(400));
        for ev in task_events(&self.gtasks, &self.task_meta, &self.schedule, self.today, days) {
            for ym in months_between(ev.start_date(), ev.last_date()) {
                self.buckets.entry((TASKS_CAL.to_string(), ym)).or_default().push(ev.clone());
            }
        }
        // what's open or being dragged stays so (Google has given a new one its id, say)
        let open = [
            self.popup.as_mut().map(|p| &mut p.key),
            self.editor.as_mut().and_then(|e| e.key.as_mut()),
            self.drag.as_mut().map(|d| &mut d.key),
            self.day_drag.as_mut().map(|d| &mut d.key),
        ];
        for key in open.into_iter().flatten().filter(|k| k.0 == TASKS_CAL) {
            if let Some(TaskRef::Google { id, .. }) = task_ref(&key.1) {
                if let Some(t) = self.gtasks.iter().find(|t| self.task_ids.same(&t.id, &id)) {
                    key.1 = format!("t|{}|{}", t.list, t.id);
                }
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
        let (mark, known) = (self.changes.mark(TASKS_CAL), self.task_meta.keys().cloned().collect());
        self.spawn(move |api| Msg::Tasks { mark, known, result: api.all_tasks() });
    }

    /// What Google Tasks has. `known`: what was remembered about tasks when it was asked.
    pub fn on_tasks(&mut self, lists: Vec<TaskList>, gtasks: Vec<GTask>, known: &HashSet<String>) {
        let first = lists.first().map(|l| l.id.clone());
        self.change_meta(|m| {
            // (from before the lists were known)
            let early: Vec<String> = m.keys().filter(|k| k.starts_with("@default\t")).cloned().collect();
            for (old, list) in early.iter().zip(first.iter().cycle()) {
                m.remove(old).map(|x| m.insert(old.replacen("@default", list, 1), x));
            }
            tasks::forget(m, known, &gtasks);
        });
        self.task_lists = lists;
        self.gtasks = gtasks;
        self.rebuild_tasks();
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

    /// A task in Google Tasks.
    pub fn gtask(&self, id: &str) -> Option<GTask> {
        self.gtasks.iter().find(|t| self.task_ids.same(&t.id, id)).cloned()
    }

    /// The same, with what's only known here.
    fn google_task(&self, id: &str) -> Option<Task> {
        let task = self.gtask(id)?;
        Some(Task::Google { meta: tasks::meta_of(&self.task_meta, &task), task })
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
        if self.demo {
            return;
        }
        let on = self.settings.notifications;
        std::thread::spawn(move || notify::apply(on));
    }

    // ------------------------------------------------------------------ changes

    /// Changes the scheduled tasks, here and on disk (only here in demo mode).
    fn change_schedule(&mut self, f: impl FnOnce(&mut Vec<SchedTask>)) {
        if self.demo {
            f(&mut self.schedule);
        } else {
            self.schedule = tasks::update_schedule(f);
        }
    }

    /// Changes what's remembered about tasks, here and on disk (only here in demo mode).
    fn change_meta(&mut self, f: impl FnOnce(&mut tasks::Metas)) {
        if self.demo {
            f(&mut self.task_meta);
        } else {
            self.task_meta = tasks::update_task_meta(f);
        }
    }

    /// Makes a change to tasks, which can be undone: `now` takes the place of `was`. `draft`: where
    /// it was typed.
    pub fn change_tasks(&mut self, said: &str, was: Vec<Task>, now: Vec<Task>, draft: Option<Box<Editor>>) {
        if let Some((nr, now, metas)) = self.swap_tasks(&was, now, &[], draft) {
            self.notify_undo(said, Undo::Tasks { nr, was, now, metas });
        }
    }

    /// Takes a change to tasks back.
    pub fn undo_tasks(&mut self, was: Vec<Task>, now: &[Task], metas: &[MetaChange]) {
        let said = if now.is_empty() { "Task restored" } else { "Change undone" };
        if self.swap_tasks(now, was, metas, None).is_some() {
            self.notify(said.into());
        }
    }

    /// Google turned a change down: what's remembered about the tasks is as it was, except what
    /// was changed again since.
    pub fn forget_metas(&mut self, metas: &[MetaChange]) {
        self.change_meta(|m| {
            let still: Vec<&MetaChange> = metas.iter().filter(|c| m.get(&c.0) == c.2.as_ref()).collect();
            tasks::metas_back(m, still);
        });
        self.rebuild_tasks();
    }

    /// Puts `now` in the place of `was`, here and at Google. `back`: what a change that's undone
    /// here did to what's remembered. Gives this change's number, `now` with the ids the new ones
    /// have, and what it did to what's remembered. None if it's too late for that.
    fn swap_tasks(&mut self, was: &[Task], mut now: Vec<Task>, back: &[MetaChange], draft: Option<Box<Editor>>) -> Option<(u64, Vec<Task>, Vec<MetaChange>)> {
        let here = |v: &[Task]| -> Vec<SchedTask> { v.iter().filter_map(|t| if let Task::Here(s) = t { Some(s.clone()) } else { None }).collect() };
        let (out, into) = (here(was), here(&now));
        if !out.is_empty() {
            if !self.demo {
                self.schedule = tasks::load_schedule();
            }
            if out.iter().any(|o| self.sched(&o.id).is_none()) {
                self.refresh_tasks();
                self.notify("Too late: it's in Google Tasks by now.".into());
                return None;
            }
        }
        let known = self.gtasks.iter().map(|t| t.id.clone()).collect();
        if !(out.is_empty() && into.is_empty()) {
            self.change_schedule(|v| tasks::swap_schedule(v, &out, &into));
            self.kick_agent();
        }
        let (asks, metas) = self.swap_google(was, &mut now, back);
        self.rebuild_tasks();
        self.task_nr += 1;
        self.send_tasks(asks, known, (out, into), draft, metas.clone());
        Some((self.task_nr, now, metas))
    }

    /// The part of that which is about Google Tasks. It's shown at once; what Google has to be told
    /// comes back. New tasks get their ids here.
    fn swap_google(&mut self, was: &[Task], now: &mut [Task], back: &[MetaChange]) -> (Vec<Ask>, Vec<MetaChange>) {
        let ids = self.task_ids.clone();
        // (with the ids they have by now)
        let mut gone: Vec<(GTask, TaskMeta, String)> = was.iter().filter_map(|t| if let Task::Google { task, meta } = t { Some((task.clone(), meta.clone(), ids.now(&task.id))) } else { None }).collect();
        let (mut asks, mut forget, mut keep) = (vec![], vec![], vec![]);
        for t in now {
            let Task::Google { task, meta } = t else { continue };
            let id = ids.now(&task.id);
            let old = gone.iter().position(|(o, _, at)| !task.id.is_empty() && o.list == task.list && *at == id).map(|i| gone.remove(i));
            if let Some((old, old_meta, _)) = old {
                let body = tasks::differences(&old, task);
                if body != json!({}) {
                    asks.push(Ask::Patch { list: task.list.clone(), id: id.clone(), body });
                }
                self.gtasks.iter_mut().filter(|x| ids.same(&x.id, &id)).for_each(|x| tasks::change_like(x, &old, task));
                task.id = id;
                if old.title != task.title || old_meta != *meta {
                    forget.push((old, old_meta, task.id.clone()));
                    keep.push((task.clone(), meta.clone()));
                }
                continue;
            }
            let new = TaskIds::fresh();
            if !task.id.is_empty() {
                self.gtasks.retain(|t| ids.now(&t.id) != id); // (it's in another list now)
                ids.instead(&id, &new);
            }
            (task.id, task.link) = (new, None);
            asks.push(Ask::Add(task.clone()));
            if task.done {
                asks.push(Ask::Patch { list: task.list.clone(), id: task.id.clone(), body: json!({ "status": "completed" }) });
            }
            self.gtasks.push(task.clone());
            keep.push((task.clone(), meta.clone()));
        }
        // (last of all: if the new ones don't work out, nothing is lost)
        for (old, meta, id) in gone {
            self.gtasks.retain(|t| ids.now(&t.id) != id);
            asks.push(Ask::Delete { list: old.list.clone(), id: id.clone() });
            forget.push((old, meta, id));
        }
        let mut metas = vec![];
        if !(forget.is_empty() && keep.is_empty()) {
            let key = |t: &GTask| tasks::series_key(&t.list, &t.title);
            let names: HashSet<String> = self.gtasks.iter().map(key).collect();
            self.change_meta(|m| {
                let before = m.clone();
                for (t, was, id) in &forget {
                    m.remove(&tasks::own_key(&t.list, &t.id));
                    m.remove(&tasks::own_key(&t.list, id));
                    // how it repeats goes along to another name
                    let along = was.rrule.is_some() && keep.iter().any(|(k, meta)| meta.rrule == was.rrule && key(k) != key(t));
                    if !names.contains(&key(t)) {
                        m.remove(&key(t));
                    } else if let Some(x) = m.get_mut(&key(t)).filter(|_| along) {
                        (x.rrule, x.start) = (None, None);
                    }
                }
                keep.iter().for_each(|(t, meta)| tasks::put_meta(m, t, meta));
                // (others with those names are as they were, too)
                tasks::metas_back(m, back.iter().filter(|c| !tasks::is_own(&c.0) && before.get(&c.0) == c.2.as_ref()));
                m.retain(|_, x| !x.is_empty());
                metas = tasks::meta_changes(&before, m);
            });
        }
        (asks, metas)
    }

    /// Tells Google. If it says no, what waited here (`out`, then `into`) is as it was before.
    fn send_tasks(&mut self, asks: Vec<Ask>, known: HashSet<String>, (out, into): (Vec<SchedTask>, Vec<SchedTask>), draft: Option<Box<Editor>>, metas: Vec<MetaChange>) {
        #[cfg(test)]
        self.asked.extend(asks.iter().cloned());
        let done = Arc::new(AtomicBool::new(asks.is_empty()));
        self.task_done = Some(done.clone());
        if self.demo || asks.is_empty() {
            return;
        }
        if asks.iter().all(|a| self.task_ids.unsent(a.id())) {
            // (only new ones: the helper can still add them if the app is closed first)
            self.unsent.insert(self.task_nr);
        }
        if asks.len() > 1 && asks.iter().any(|a| matches!(a, Ask::Add(_))) {
            self.undo_now = None; // (not again if it fails: what got there would be there twice)
        }
        let (nr, ids) = (self.task_nr, self.task_ids.clone());
        let job = TaskJob::new(asks, known, ids.clone());
        self.change(vec![TASKS_CAL.into()], move |api| {
            let result = job.run(api);
            match &result {
                Ok(()) => {
                    tasks::update_task_meta(|m| ids.settle(m));
                    done.store(true, Ordering::Relaxed);
                }
                Err(e) if !can_wait(e) && !(out.is_empty() && into.is_empty()) => _ = tasks::update_schedule(|v| tasks::swap_schedule(v, &into, &out)),
                Err(_) => {}
            }
            let draft = if result.is_err() { draft.clone() } else { None };
            Msg::TaskDone { nr, result, draft, metas: metas.clone() }
        });
    }

    /// The app is closed, and there's no connection: the helper adds the new tasks later.
    pub fn leave_tasks_to_helper(&mut self) {
        let later = |t: &GTask| SchedTask {
            id: tasks::new_id(),
            list: t.list.clone(),
            title: t.title.clone(),
            notes: t.notes.clone(),
            date: t.due.unwrap_or(self.today),
            minute: tasks::meta_of(&self.task_meta, t).minute,
            tried: true,
            ..Default::default()
        };
        let later: Vec<SchedTask> = self.gtasks.iter().filter(|t| !t.done && self.task_ids.unsent(&t.id)).map(later).collect();
        if !later.is_empty() {
            tasks::update_schedule(|v| v.extend(later));
            notify::apply(self.settings.notifications);
        }
    }

    /// A task that waited here, as one in Google Tasks.
    fn to_google(&self, t: &SchedTask, date: NaiveDate) -> Task {
        let list = if t.list.is_empty() { self.default_task_list() } else { t.list.clone() };
        let task = GTask { list, title: t.title.clone(), notes: t.notes.clone(), due: Some(date), ..Default::default() };
        let meta = tasks::timed(&self.task_meta, &self.gtasks, &task, t.minute);
        Task::Google { task, meta }
    }

    /// Where a task belongs: here until its time comes, then in Google Tasks.
    fn placed(&self, t: SchedTask) -> Task {
        if t.rrule.is_some() || t.at(t.date) > right_now() { Task::Here(t) } else { self.to_google(&t, t.date) }
    }

    pub fn toggle_task(&mut self, id: &str) {
        let Some(was) = self.google_task(id) else { return };
        let mut now = was.clone();
        let Task::Google { task, .. } = &mut now else { return };
        task.done = !task.done;
        let said = if task.done { "Task completed" } else { "Task marked not done" };
        self.change_tasks(said, vec![was], vec![now], None);
    }

    pub fn delete_task(&mut self, r: TaskRef) {
        match r {
            TaskRef::Google { id, .. } => {
                if let Some(was) = self.google_task(&id) {
                    self.change_tasks("Task deleted", vec![was], vec![], None);
                }
            }
            TaskRef::Sched { id, .. } => {
                if let Some(t) = self.sched(&id) {
                    self.change_tasks("Task deleted", vec![Task::Here(t)], vec![], None);
                }
            }
            TaskRef::Repeat { list, title, .. } => {
                // only stops showing the repeats here; Google Tasks keeps its own rule
                let Some(was) = self.latest(&list, &title).and_then(|t| self.google_task(&t.id)) else { return };
                let mut now = was.clone();
                if let Task::Google { meta, .. } = &mut now {
                    (meta.rrule, meta.start) = (None, None);
                }
                self.change_tasks("Upcoming repeats hidden (Google Tasks still repeats it)", vec![was], vec![now], None);
            }
        }
    }

    /// The latest task of that name.
    fn latest(&self, list: &str, title: &str) -> Option<&GTask> {
        self.gtasks.iter().filter(|t| t.list == list && t.title.trim() == title).max_by_key(|t| t.due)
    }

    /// A task was dragged: new date, and a new time (none if it's `all_day`).
    pub fn move_task(&mut self, ev: &Event, start: DateTime<Local>, all_day: bool) {
        if start == ev.start && all_day == ev.all_day {
            return; // a resize: tasks have no length
        }
        let date = start.date_naive();
        let minute = (!all_day).then(|| minute_of_day(&start));
        match task_ref(&ev.id) {
            Some(TaskRef::Google { id, .. }) => {
                let Some(was) = self.google_task(&id) else { return };
                let mut now = was.clone();
                let Task::Google { task, meta } = &mut now else { return };
                task.due = Some(date);
                if minute != meta.minute {
                    *meta = tasks::timed(&self.task_meta, &self.gtasks, task, minute);
                }
                self.change_tasks("Task moved", vec![was], vec![now], None);
            }
            Some(TaskRef::Sched { id, date: on }) => {
                let Some(t) = self.sched(&id) else { return };
                let mut new = SchedTask { date, minute, ..t.clone() };
                let Some(rule) = t.rule() else {
                    let now = self.placed(new);
                    return self.change_tasks("Task moved", vec![Task::Here(t)], vec![now], None);
                };
                match recur::moved(&rule, t.date, on, date) {
                    Some(m) => {
                        new.rrule = Some(m.rule.to_rrule(true));
                        self.scope = Some(ScopeDialog { ev: ev.clone(), edit: Edit::Delete, task: Some(new), allow: ANY_SCOPE, choice: Scope::This, draft: None });
                    }
                    // (it repeats in a way that can't go along)
                    None => self.change_sched(ev, Some(&new), Scope::This, None),
                }
            }
            _ => {}
        }
    }

    /// Changes one, some or all of a repeating task that waits here. `new`: what the one on `ev`
    /// is now (None deletes it).
    pub fn change_sched(&mut self, ev: &Event, new: Option<&SchedTask>, scope: Scope, draft: Option<Box<Editor>>) {
        let Some(TaskRef::Sched { id, date }) = task_ref(&ev.id) else { return };
        let Some(t) = self.sched(&id) else { return };
        let now = t.changed(date, new, scope, &tasks::new_id()).into_iter().map(|t| self.placed(t)).collect();
        let said = match (new, scope) {
            (None, Scope::This) => "Task deleted",
            (None, _) => "Tasks deleted",
            (_, Scope::This) => "Task changed",
            _ => "Tasks changed",
        };
        self.change_tasks(said, vec![Task::Here(t)], now, draft);
    }

    /// Takes one occurrence out of a scheduled task; `add` puts it in Google Tasks right away.
    pub(crate) fn take_one(&mut self, id: &str, date: NaiveDate, add: bool) {
        let Some(t) = self.sched(id) else { return };
        let mut now: Vec<Task> = t.changed(date, None, Scope::This, "").into_iter().map(Task::Here).collect();
        if add {
            now.push(self.to_google(&t, date));
        }
        self.change_tasks(if add { "Added to Google Tasks" } else { "Skipped this one" }, vec![Task::Here(t)], now, None);
    }

    pub(crate) fn move_to_today(&mut self, ids: &[String]) {
        let was: Vec<Task> = ids.iter().filter_map(|id| self.google_task(id)).collect();
        let mut now = was.clone();
        for t in &mut now {
            if let Task::Google { task, .. } = t {
                task.due = Some(self.today);
            }
        }
        let said = if was.len() == 1 { "Task moved to today".to_string() } else { format!("{} tasks moved to today", was.len()) };
        self.change_tasks(&said, was, now, None);
    }

    // ------------------------------------------------------------------ editor

    /// `hide`: take a Google task out of Google Tasks until its time. `timed`: start with a time.
    pub fn open_task_editor(&mut self, ev: &Event, hide: bool, timed: bool) {
        let was = match task_ref(&ev.id) {
            Some(TaskRef::Google { id, .. }) => self.google_task(&id),
            // (the series is edited through its latest instance)
            Some(TaskRef::Repeat { list, title, .. }) => self.latest(&list, &title).and_then(|t| self.google_task(&t.id)),
            Some(TaskRef::Sched { id, .. }) => self.sched(&id).map(Task::Here),
            None => None,
        };
        let Some(was) = was else { return };
        let now = right_now();
        let mut e = self.blank_editor(self.default_cal().unwrap_or_default(), now, now, true);
        e.task = true;
        e.key = Some(ev.key());
        let minute = match &was {
            Task::Google { task: t, meta } => {
                (e.title, e.description) = (t.title.clone(), t.notes.clone());
                e.sd = t.due.unwrap_or(self.today);
                e.undated = t.due.is_none();
                e.rule = meta.rule().map(|r| r.0);
                e.task_list = t.list.clone();
                e.task_hide = hide;
                meta.minute.or((hide || timed).then_some(9 * 60))
            }
            Task::Here(t) => {
                (e.title, e.description) = (t.title.clone(), t.notes.clone());
                e.sd = if let Some(TaskRef::Sched { date, .. }) = task_ref(&ev.id) { date } else { t.date };
                e.rule = t.rule();
                e.task_list = if t.list.is_empty() { self.default_task_list() } else { t.list.clone() };
                t.minute
            }
        };
        e.all_day = minute.is_none();
        e.sm = minute.unwrap_or(9 * 60);
        e.ed = e.sd;
        // (Google's own repeat stays where it is when this one goes to another day)
        e.on = matches!(was, Task::Here(_)).then_some(e.sd);
        e.orig_rule = e.rule.clone();
        e.custom = e.is_custom();
        e.picker_month = month_start(ym_of(e.sd));
        e.first_frame = !hide;
        e.task_was = Some(was);
        self.popup = None;
        self.editor = Some(e);
    }

    /// A new task like that one.
    pub fn duplicate_task(&mut self, ev: &Event) {
        self.open_task_editor(ev, false, false);
        if let Some(e) = &mut self.editor {
            (e.key, e.task_was, e.on, e.orig_rule) = (None, None, None, None);
        }
    }

    /// "Convert to task": a task editor filled in from the event (title, notes, date, time and,
    /// for a repeating event, the same repeat). Saving it can remove the event.
    pub fn open_convert_to_task(&mut self, ev: &Event) {
        if ev.cal_id == TASKS_CAL || ev.birthday() {
            return;
        }
        let mut e = self.blank_editor(self.default_cal().unwrap_or_default(), ev.start, ev.start, true);
        e.task = true;
        e.title = ev.title.trim().to_string();
        let more = [("Location", Some(ev.location.trim())), ("Video call", ev.meet.as_deref())];
        let mut notes: Vec<String> = more.iter().filter_map(|(what, x)| x.filter(|x| !x.is_empty()).map(|x| format!("{what}: {x}"))).collect();
        let text = strip_html(&ev.description).trim().to_string();
        if !text.is_empty() {
            notes.extend((!notes.is_empty()).then(String::new));
            notes.push(text);
        }
        e.description = notes.join("\n");
        e.ed = e.sd;
        e.all_day = ev.all_day;
        e.sm = if ev.all_day { 9 * 60 } else { minute_of_day(&ev.start) };
        e.convert_remove = self.writable(ev);
        e.convert_from = Some(ev.clone());
        self.load_rule(&mut e, ev);
        self.popup = None;
        self.editor = Some(e);
    }

    /// Sidebar lists of open tasks that aren't on the days ahead: those that should be done by now,
    /// and those without a date.
    pub fn open_tasks_ui(&mut self, ui: &mut egui::Ui) {
        if self.cal(TASKS_CAL).is_some_and(|c| !self.cal_visible(c)) {
            return;
        }
        let pal = self.pal;
        let mut late: Vec<GTask> = vec![];
        let mut undated: Vec<GTask> = vec![];
        for t in self.gtasks.iter().filter(|t| !t.done && !t.title.trim().is_empty()) {
            match t.due {
                Some(d) if d < self.today => late.push(t.clone()),
                None => undated.push(t.clone()),
                _ => {}
            }
        }
        late.sort_by(|a, b| b.due.cmp(&a.due).then_with(|| a.title.cmp(&b.title)));
        undated.sort_by_key(|t| t.title.to_lowercase());
        for (name, list) in [("Overdue", late), ("No date", undated)] {
            if list.is_empty() {
                continue;
            }
            const SHOW: usize = 30;
            ui.add_space(4.0);
            let head = RichText::new(format!("{name} ({})", list.len())).font(crate::theme::bold(14.0)).color(pal.text);
            egui::CollapsingHeader::new(head).id_salt(name).default_open(list.len() <= 12).show(ui, |ui| {
                for t in list.iter().take(SHOW) {
                    self.open_task_row(ui, t);
                }
                if list.len() > SHOW {
                    ui.label(RichText::new(format!("+{} more in Google Tasks", list.len() - SHOW)).size(12.0).color(pal.dim));
                }
                if name == "Overdue" && ui.link(RichText::new(if list.len() == 1 { "Move to today" } else { "Move all to today" }).size(12.5)).clicked() {
                    let ids: Vec<String> = list.iter().map(|t| t.id.clone()).collect();
                    self.move_to_today(&ids);
                }
            });
        }
    }

    /// An open task in a list: tick it to complete it, click it to open it.
    pub fn open_task_row(&mut self, ui: &mut egui::Ui, t: &GTask) {
        let pal = self.pal;
        ui.horizontal(|ui| {
            let tick = ui.add(egui::Label::new(RichText::new(icon::CIRCLE).size(14.0).color(pal.dim)).sense(Sense::click()));
            if tick.on_hover_text("Mark completed").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.toggle_task(&t.id);
            }
            let title = if t.title.trim().is_empty() { "(No title)" } else { t.title.trim() };
            let row = |ui: &mut egui::Ui| bidi_text(ui, title, font(13.0), pal.text, 1);
            let r = match t.due {
                Some(d) => {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(short_day(d)).size(12.0).color(if d < self.today { pal.danger } else { pal.dim }));
                        row(ui)
                    })
                    .inner
                }
                None => row(ui),
            };
            let resp = ui.interact(r, ui.scope_id().with(("open_task", &t.list, &t.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let hint = if t.due.is_some() { "Click to open" } else { "Click to open and give it a date" };
            let tip = if t.notes.trim().is_empty() { hint.to_string() } else { format!("{}\n\n{hint}", t.notes.trim()) };
            if crate::bidi::tip(resp, &tip).clicked() {
                let key = (TASKS_CAL.to_string(), format!("t|{}|{}", t.list, t.id));
                if t.due.is_some() {
                    self.actions.push(crate::app::Action::Popup(key, r));
                } else {
                    self.open_task_editor(&Event { id: key.1, cal_id: key.0, ..Default::default() }, false, false);
                }
            }
        });
    }

    /// When a task will reach Google Tasks, as shown in the editor.
    fn task_when_text(&self, ed: &Editor) -> String {
        let google = matches!(ed.task_was, Some(Task::Google { .. }));
        let later = !ed.undated && local_at(ed.sd, if ed.all_day { 0 } else { ed.sm as i64 }) > right_now();
        let time = if ed.all_day { "the start of the day".to_string() } else { fmt_minutes(ed.sm, self.settings.use_24h) };
        if google && ed.rule.is_some() {
            return "Google Tasks repeats it on its own; it just doesn't tell other apps. Set the same repeat as in Google and the upcoming ones show here.".into();
        }
        if google && !(ed.task_hide && later) {
            return if ed.all_day || ed.undated {
                "Already in Google Tasks.".into()
            } else {
                "Already in Google Tasks. Google only shares a task's date with other apps, so this time is remembered here.".into()
            };
        }
        match &ed.rule {
            Some(_) if !ed.undated => format!("Each one appears in Google Tasks on its day at {time}, not before."),
            _ if later => format!("Appears in Google Tasks on {} at {time}, not before.", ed.sd.format("%a, %b %-d")),
            _ => "Will be added to Google Tasks now.".into(),
        }
    }

    pub fn task_main(&mut self, ui: &mut egui::Ui, ed: &mut Editor, h24: bool, monday: bool) {
        let pal = self.pal;
        let ic = |ui: &mut egui::Ui, s: &str| {
            ui.add_sized([24.0, 30.0], egui::Label::new(RichText::new(s).size(16.0).color(pal.dim)));
        };
        let google = matches!(ed.task_was, Some(Task::Google { .. }));
        if let Some(ev) = &ed.convert_from {
            ui.horizontal(|ui| {
                ic(ui, icon::TASK);
                if self.writable(ev) {
                    let what = if ev.recurring() && ed.rule.is_some() { "Remove the event (this and following) from the calendar" } else { "Remove the event from the calendar" };
                    crate::theme::check(ui, &mut ed.convert_remove, what);
                } else {
                    ui.label(RichText::new("The event stays in its calendar (you can't change it).").size(12.5).color(pal.dim));
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            ic(ui, icon::CLOCK);
            let date = if ed.undated { "No date".to_string() } else { ed.sd.format("%a, %b %-d, %Y").to_string() };
            if ui.selectable_label(ed.picker == 1, date).on_hover_text("Choose a date").clicked() {
                ed.picker = if ed.picker == 1 { 0 } else { 1 };
                ed.picker_month = month_start(ym_of(ed.sd));
            }
            if ed.undated {
                return;
            }
            if ed.rule.is_none() && ui.add(Button::new(RichText::new(icon::CLOSE).size(9.0).color(pal.dim)).frame(false)).on_hover_text("No date").clicked() {
                ed.undated = true;
                ed.picker = 0;
                return;
            }
            if !ed.all_day {
                time_box(ui, "task_t", &mut ed.sm, None, h24);
            }
            ui.add_space(8.0);
            let mut timed = !ed.all_day;
            if crate::theme::check(ui, &mut timed, "At a time").changed() {
                ed.set_all_day(!timed, 30, (ed.sd == self.today).then(|| minute_of_day(&right_now())));
            }
        });
        if ed.picker == 1 {
            ui.horizontal(|ui| {
                ui.add_space(32.0);
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    if let Some(d) = views::mini_month(ui, "task_ed", &mut ed.picker_month, ed.sd, self.today, monday, pal, None, true, None) {
                        ed.set_day(d);
                        ed.picker = 0;
                    }
                });
            });
        }
        if !ed.undated {
            ui.horizontal(|ui| {
                ui.add_space(32.0);
                self.repeat_combo(ui, ed);
            });
            if ed.custom && ed.rule.is_some() {
                self.custom_rule(ui, ed, monday);
            }
            let later = local_at(ed.sd, if ed.all_day { 0 } else { ed.sm as i64 }) > right_now();
            if google && ed.rule.is_none() && later {
                ui.horizontal(|ui| {
                    ui.add_space(32.0);
                    crate::theme::check(ui, &mut ed.task_hide, "Hide from Google Tasks until then");
                });
            }
        }
        ui.horizontal(|ui| {
            ui.add_space(32.0);
            ui.label(RichText::new(self.task_when_text(ed)).size(12.5).color(pal.accent));
        });
        ui.horizontal(|ui| {
            ic(ui, icon::TASK);
            let mut lists = self.task_lists.clone();
            if lists.is_empty() {
                lists.push(TaskList { id: "@default".into(), title: "My Tasks".into() });
            }
            let name = self.list_name(&ed.task_list);
            let shown = ui.add_enabled_ui(!(google && ed.rule.is_some()), |ui| {
                ComboBox::from_id_salt("task_list").selected_text(crate::bidi::one_line(ui, &name, 200.0)).width(220.0).show_ui(ui, |ui| {
                    for l in &lists {
                        if ui.selectable_label(l.id == ed.task_list, crate::bidi::one_line(ui, &l.title, 260.0)).clicked() {
                            ed.task_list = l.id.clone();
                        }
                    }
                });
            });
            if google && ed.rule.is_some() {
                shown.response.on_hover_text("Google can't put a repeating task in another list.");
            }
        });
        ui.horizontal_top(|ui| {
            ic(ui, icon::TEXT);
            crate::bidi::text_edit(ui, &mut ed.description, font(14.0), true, "task_notes", |t| {
                t.hint_text("Add description").desired_rows(4).desired_width(f32::INFINITY)
            });
        });
    }

    /// The task that's open in the editor, the way it is now. (The helper may have put it into
    /// Google Tasks meanwhile.)
    fn task_now(&self, ed: &Editor) -> Option<Task> {
        match ed.task_was.as_ref()? {
            // as it was then: what was changed elsewhere since stays
            t @ Task::Google { task, .. } => self.gtask(&task.id).map(|_| t.clone()),
            Task::Here(t) => {
                let on = ed.on.unwrap_or(t.date);
                if let Some(now) = self.sched(&t.id).filter(|x| !x.pending_between(on, on).is_empty()) {
                    return Some(Task::Here(now));
                }
                let made = self.gtasks.iter().find(|g| !g.done && g.due == Some(on) && g.title.trim() == t.title.trim())?;
                self.google_task(&made.id)
            }
        }
    }

    /// Validates the editor and saves the task. Returns false if the editor should stay open.
    pub fn save_task(&mut self, ed: &mut Editor) -> bool {
        ed.error = match &ed.rule {
            _ if ed.title.trim().is_empty() => Some("Add a title for the task.".into()),
            Some(r) if r.freq == Freq::Weekly && r.byday.is_empty() => Some("Pick at least one day of the week to repeat on.".into()),
            _ => None,
        };
        if ed.error.is_some() {
            return false;
        }
        if !self.demo {
            self.schedule = tasks::load_schedule();
        }
        if self.settings.default_task_list.as_ref() != Some(&ed.task_list) {
            self.settings.default_task_list = Some(ed.task_list.clone());
            self.save_settings();
        }
        let was = self.task_now(ed);
        let draft = Some(Box::new(ed.clone()));
        let (title, notes) = match &was {
            Some(Task::Google { task, .. }) => (task.title.as_str(), task.notes.as_str()),
            Some(Task::Here(t)) => (t.title.as_str(), t.notes.as_str()),
            None => ("", ""),
        };
        // (what's typed the same way stays exactly what it was)
        let text = |new: &str, old: &str| if new.trim() == old.trim() { old.to_string() } else { new.trim().to_string() };
        let (title, notes, list) = (text(&ed.title, title), text(&ed.description, notes), ed.task_list.clone());
        let minute = (!ed.all_day && !ed.undated).then_some(ed.sm);
        let due = (!ed.undated).then_some(ed.sd);
        let later = due.is_some_and(|d| local_at(d, minute.unwrap_or(0) as i64) > right_now());
        let rule = ed.rule.clone().filter(|_| !ed.undated);

        if let Some(Task::Google { task, meta }) = was.as_ref().filter(|_| !(ed.task_hide && later && rule.is_none())) {
            let new = GTask { list, title, notes, due, ..task.clone() };
            let asked = matches!(ed.task_was, Some(Task::Google { .. })); // (its repeat is Google's)
            let (rrule, start) = match rule {
                _ if !asked || ed.rule == ed.orig_rule => (meta.rrule.clone(), meta.start),
                Some(r) => (Some(r.to_rrule(true)), due),
                None => (None, None),
            };
            let same_name = tasks::series_key(&new.list, &new.title) == tasks::series_key(&task.list, &task.title);
            let others = tasks::timed(&self.task_meta, &self.gtasks, &new, minute);
            let meta = match &rrule {
                _ if minute == meta.minute && same_name => TaskMeta { rrule, start, ..meta.clone() },
                // (all those with its name are about one task)
                Some(_) => TaskMeta { minute, rrule, start, own: false },
                None if same_name => TaskMeta { rrule, start, ..others },
                // (another task with its new name may repeat: that one still does)
                None => others,
            };
            let new = Task::Google { task: new, meta };
            if was.as_ref() != Some(&new) {
                self.change_tasks("Task saved", was.into_iter().collect(), vec![new], draft);
            }
            return true;
        }

        let base = match &was {
            Some(Task::Here(t)) => t.clone(),
            _ => SchedTask { id: tasks::new_id(), ..Default::default() },
        };
        let mut new = SchedTask { list, title, notes, date: ed.sd, minute, rrule: rule.as_ref().map(|r| r.to_rrule(true)), ..base };
        if let (Some(Task::Here(t)), Some(on)) = (was.as_ref().filter(|t| matches!(t, Task::Here(t) if t.rrule.is_some())), ed.on) {
            // one of several: which ones is it about?
            let same_rule = ed.rule == ed.usual_rule();
            let same = |a: &SchedTask, b: &SchedTask| (&a.title, &a.notes, &a.list, a.minute) == (&b.title, &b.notes, &b.list, b.minute);
            if same(&new, t) && same_rule && new.date == on {
                return true;
            }
            let ev = task_event(format!("s|{}|{on}", t.id), &t.title, &t.notes, on, t.minute, "task_sched");
            let allow: &'static [Scope] = if same_rule { ANY_SCOPE } else { &[Scope::Following, Scope::All] };
            self.scope = Some(ScopeDialog { ev, edit: Edit::Delete, task: Some(new), allow, choice: allow[0], draft });
            return true;
        }
        if let Some(r) = &rule {
            new.date = r.first_from(ed.sd);
            new.skip = ed.task_skip.iter().copied().filter(|d| *d >= new.date).collect();
        }
        let now = if ed.undated {
            let task = GTask { list: new.list, title: new.title, notes: new.notes, ..Default::default() };
            Task::Google { meta: tasks::timed(&self.task_meta, &self.gtasks, &task, None), task }
        } else {
            self.placed(new)
        };
        if was.as_ref() == Some(&now) {
            return true;
        }
        let said = match &now {
            Task::Here(t) if t.rrule.is_some() => "Repeating task saved".to_string(),
            Task::Here(t) => {
                let time = t.minute.map(|m| format!(" at {}", fmt_minutes(m, self.settings.use_24h))).unwrap_or_default();
                format!("Task will appear in Google Tasks on {}{time}", short_day(t.date))
            }
            _ if was.is_none() => "Task created".into(),
            _ => "Task saved".into(),
        };
        if was.is_none() {
            self.show_calendar(TASKS_CAL);
        }
        self.change_tasks(&said, was.into_iter().collect(), vec![now], draft);
        true
    }

    // ------------------------------------------------------------------ popup

    pub fn task_popup(&mut self, ctx: &egui::Context, p: Popup, ev: Event) {
        let Some(r) = task_ref(&ev.id) else { return };
        let list_open = egui::Popup::is_any_open(ctx); // (Esc closes that first)
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let color = self.ev_color(&ev);
        let google = if let TaskRef::Google { id, .. } = &r { self.gtask(id) } else { None };
        let sched = if let TaskRef::Sched { id, .. } = &r { self.sched(id) } else { None };
        let (list, rule) = match (&r, &google, &sched) {
            (TaskRef::Google { list, .. }, Some(t), _) => (list.clone(), tasks::meta_of(&self.task_meta, t).rule()),
            (TaskRef::Repeat { list, title, .. }, ..) => (list.clone(), self.task_meta.get(&tasks::series_key(list, title)).and_then(|m| m.rule())),
            (TaskRef::Sched { .. }, _, Some(s)) => (if s.list.is_empty() { self.default_task_list() } else { s.list.clone() }, s.rule().map(|r| (r, s.date))),
            _ => return,
        };
        let done = ev.event_type == DONE;
        let late = google.is_some() && !done && ev.start_date() < self.today;
        let repeat = matches!(r, TaskRef::Repeat { .. });
        let w = 380.0;
        let screen = ctx.content_rect();
        let mut keep = true;
        let mut act: Option<TaskAct> = None;

        let id = Id::unique("task_popup");
        let resp = egui::Window::new("task")
            .id(id)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(card_pos(ctx, id, p.anchor, w + 28.0, 300.0))
            .min_height(screen.height() - 20.0) // (how high it may be)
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
                    if icon_button(ui, icon::DELETE, if repeat { "Stop showing the upcoming repeats here" } else { "Delete task (Del)" }).clicked() {
                        act = Some(TaskAct::Delete);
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
                let small = |ui: &mut egui::Ui, text: &str| {
                    ui.label(RichText::new(text).size(12.5).color(pal.dim));
                };
                egui::ScrollArea::vertical().max_height((screen.height() - 90.0).max(160.0)).show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        let (rr, tick) = ui.allocate_exact_size(vec2(40.0, 28.0), if google.is_some() { Sense::click() } else { Sense::hover() });
                        ui.painter().text(rr.center(), egui::Align2::CENTER_CENTER, if done { icon::CHECKED } else { icon::CIRCLE }, font(17.0), color);
                        if google.is_some() {
                            let tick = tick.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if done { "Mark uncompleted" } else { "Mark completed" });
                            if tick.clicked() {
                                act = Some(TaskAct::Toggle);
                            }
                        }
                        ui.vertical(|ui| {
                            let fmt = if done { struck(font(21.0), pal.text) } else { TextFormat::simple(font(21.0), pal.text) };
                            bidi_text_fmt(ui, &ev.title_or_default(), fmt, 4);
                            let time = if ev.all_day { String::new() } else { format!(" · {}", fmt_time(&ev.start, h24)) };
                            ui.label(RichText::new(format!("{}{time}", long_day(ev.start_date()))).color(if late { pal.danger } else { pal.dim }));
                            if let Some((rule, start)) = &rule {
                                small(ui, &format!("{}  {}", icon::REPEAT, rule.describe(*start)));
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if repeat {
                        row(ui, icon::REPEAT, &mut |ui| {
                            small(ui, "Upcoming repeat. Google Tasks adds it itself when its turn comes; it's shown here because Google doesn't share upcoming repeats with other apps.");
                        });
                    }
                    if let Some(s) = &sched {
                        row(ui, icon::CLOCK, &mut |ui| {
                            let t = if ev.all_day { "the start of the day".into() } else { fmt_time(&ev.start, h24) };
                            ui.label(RichText::new(format!("Not in Google Tasks yet. It will appear on {} at {t}.", short_day(ev.start_date()))).color(pal.text));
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
                    if !ev.description.trim().is_empty() {
                        row(ui, icon::TEXT, &mut |ui| {
                            egui::ScrollArea::vertical().id_salt("notes").max_height((screen.height() - 440.0).max(180.0)).show(ui, |ui| {
                                bidi_text(ui, ev.description.trim(), font(13.5), pal.text, usize::MAX);
                            });
                            links_ui(ui, &ev.description);
                        });
                    }
                    row(ui, icon::TASK, &mut |ui| {
                        bidi_text(ui, &self.list_name(&list), font(14.0), pal.text, 1);
                    });
                    if let Some(t) = &google {
                        if ev.all_day && !done {
                            row(ui, icon::CLOCK, &mut |ui| {
                                small(ui, "No time here: Google shares only the date of a task with other apps.");
                                if ui.button("Set the time…").clicked() {
                                    act = Some(TaskAct::Edit { hide: false, timed: true });
                                }
                            });
                        }
                        if ev.start_date() > self.today && !done && rule.is_none() {
                            row(ui, icon::LOCK, &mut |ui| {
                                small(ui, "Already visible in Google Tasks.");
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
                            if late && ui.button("Move to today").clicked() {
                                act = Some(TaskAct::Today);
                            }
                            if let Some(l) = &t.link {
                                if ui.button("Open in Google Tasks").clicked() {
                                    let _ = crate::model::open_web(l);
                                }
                            }
                        });
                    }
                });
            });
        if let Some(rr) = &resp {
            crate::anim::pop(ctx, "event_popup", rr.response.layer_id, rr.response.rect, 6.0);
            if p.opened == self.frame_nr {
                ctx.move_to_top(rr.response.layer_id); // (above the list it was opened from)
            }
            if p.opened != self.frame_nr && rr.response.clicked_elsewhere() && self.editor.is_none() && !list_open {
                keep = false;
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) && !list_open {
            keep = false;
        }
        if let Some(a) = act {
            keep &= matches!(a, TaskAct::Toggle);
            self.do_task(&ev, a);
        }
        if keep && self.editor.is_none() {
            self.popup = Some(p);
        }
    }

    fn do_task(&mut self, ev: &Event, act: TaskAct) {
        match (act, task_ref(&ev.id)) {
            (TaskAct::Toggle, Some(TaskRef::Google { id, .. })) => self.toggle_task(&id),
            (TaskAct::Today, Some(TaskRef::Google { id, .. })) => self.move_to_today(&[id]),
            (TaskAct::AddNow, Some(TaskRef::Sched { id, date })) => self.take_one(&id, date, true),
            (TaskAct::Skip, Some(TaskRef::Sched { id, date })) => self.take_one(&id, date, false),
            (TaskAct::Edit { hide, timed }, _) => self.open_task_editor(ev, hide, timed),
            (TaskAct::Duplicate, _) => self.duplicate_task(ev),
            (TaskAct::Delete, _) => self.request_delete(ev.key()),
            _ => {}
        }
    }

    /// Right-click menu for a task.
    pub fn task_menu(&mut self, ui: &mut egui::Ui, ev: &Event) {
        ui.set_min_width(220.0);
        let Some(r) = task_ref(&ev.id) else { return };
        let mut act = None;
        let mut item = |ui: &mut egui::Ui, ic: &str, text: &str, a: TaskAct| {
            if ui.button(format!("{ic}   {text}")).clicked() {
                act = Some(a);
                ui.close();
            }
        };
        let done = ev.event_type == DONE;
        if let TaskRef::Google { .. } = &r {
            item(ui, icon::CHECKED, if done { "Mark uncompleted" } else { "Mark completed" }, TaskAct::Toggle);
            if !done && ev.start_date() < self.today {
                item(ui, icon::CALENDAR, "Move to today", TaskAct::Today);
            }
        }
        item(ui, icon::EDIT, "Edit", TaskAct::Edit { hide: false, timed: false });
        item(ui, icon::COPY, "Duplicate", TaskAct::Duplicate);
        if let TaskRef::Sched { id, .. } = &r {
            item(ui, icon::UPLOAD, "Add to Google Tasks now", TaskAct::AddNow);
            if self.sched(id).is_some_and(|s| s.rrule.is_some()) {
                item(ui, icon::RIGHT, "Skip this one", TaskAct::Skip);
            }
        }
        item(ui, icon::DELETE, if matches!(r, TaskRef::Repeat { .. }) { "Hide the upcoming repeats" } else { "Delete" }, TaskAct::Delete);
        if let Some(a) = act {
            self.do_task(ev, a);
        }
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
            (format!("{} is turned off in your Google Cloud project. Enable it, wait a minute, then Retry.", api_name(&n)), "Enable it", url)
        };
        egui::Area::new(Id::unique("api_notice")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, 64.0)).order(egui::Order::Foreground).show(ctx, |ui| {
            Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_max_width(560.0);
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(icon::TASK).size(18.0).color(pal.accent));
                    ui.add(egui::Label::new(RichText::new(text).color(pal.text)).wrap());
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
