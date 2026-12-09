//! Background reminders: `gcal.exe --background`.
//!
//! A tiny headless process (no window, no egui, no renderer) that keeps a tray icon,
//! syncs the next two days of events every few minutes, and pops Windows notifications
//! when an event's reminder is due. It is registered under HKCU\...\Run so it starts with
//! Windows, which means reminders arrive even when the calendar window isn't open.
//! The main app turns it on/off from Settings; the tray menu can pause it or turn it off.

use crate::api::Api;
use crate::auth;
use crate::config::{self, Settings};
use crate::model::{Event, fmt_time_range};
use chrono::{DateTime, Duration, Local};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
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
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "gcal-rs notifications";
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

const CMD_OPEN: usize = 1;
const CMD_PAUSE: usize = 2;
const CMD_OFF: usize = 3;
const CMD_QUIT: usize = 4;
const CMD_SYNC: usize = 5;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let v: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    dst[..v.len()].copy_from_slice(&v);
    dst[v.len()] = 0;
}

fn find_agent() -> HWND {
    let class = wide(CLASS);
    unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) }
}

pub fn agent_running() -> bool {
    !find_agent().is_null()
}

pub fn start_agent() {
    if agent_running() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--background").spawn();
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

pub fn set_autostart(enable: bool) {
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

/// Shows a sample reminder, so the user can see what notifications look like.
pub fn test_notification() {
    let s = Settings::load();
    crate::toast::register();
    let lines = vec!["In 10 min · 10:00 – 11:00".to_string(), "This is how reminders will look".to_string()];
    let t = crate::toast::Toast { title: "Test reminder", lines: &lines, join: None, sound: s.notify_sound, snooze: s.snooze_minutes, reminder: true };
    if let Err(e) = crate::toast::show(&t) {
        eprintln!("toast failed: {e}");
    }
}

/// Whether the helper is needed: notifications on, or tasks waiting to be added to Google Tasks.
pub fn wanted(settings: &Settings) -> bool {
    settings.notifications || !crate::tasks::load_schedule().is_empty()
}

/// Start or stop the background helper (autostart + running process). `notifications` is the
/// user's setting; the helper still runs without it while scheduled tasks are pending.
pub fn apply(notifications: bool) {
    let mut s = Settings::load();
    s.notifications = notifications;
    let enabled = wanted(&s);
    set_autostart(enabled);
    if enabled {
        start_agent();
        poke_agent();
    } else {
        stop_agent()
    }
}

// ------------------------------------------------------------------ agent

#[derive(Clone)]
struct Due {
    key: String,
    at: DateTime<Local>,
    title: String,
    body: String,
    join: Option<String>,
    /// A task just added to Google Tasks (not an event reminder).
    task: bool,
}

#[derive(Default)]
struct Shared {
    dues: Mutex<Vec<Due>>,
    error: Mutex<Option<String>>,
    /// Tasks the sync thread just created, to announce.
    created: Mutex<Vec<Due>>,
}

struct Agent {
    hwnd: HWND,
    icon: HICON,
    shared: Arc<Shared>,
    wake: mpsc::Sender<()>,
    fired: HashMap<String, i64>,
    queue: VecDeque<Due>,
    paused_until: Option<Instant>,
    reauth_shown: bool,
    taskbar_created: u32,
}

thread_local! {
    static AGENT: RefCell<Option<Agent>> = const { RefCell::new(None) };
}

fn fired_path() -> std::path::PathBuf {
    config::data_dir().join("notified.json")
}

fn load_fired() -> HashMap<String, i64> {
    std::fs::read_to_string(fired_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_fired(m: &HashMap<String, i64>) {
    if let Ok(s) = serde_json::to_string(m) {
        config::write_atomic(&fired_path(), s);
    }
}

/// Reminders due in the next two days, from every visible calendar.
fn collect(api: &Api) -> Result<Vec<Due>, String> {
    let settings = Settings::load();
    let cals = api.calendars()?;
    let now = Local::now();
    let (min, max) = ((now - Duration::hours(1)).to_utc(), (now + Duration::days(2)).to_utc());
    let mut out = vec![];
    for c in &cals {
        if !settings.cal_visible.get(&c.id).copied().unwrap_or(c.selected) {
            continue;
        }
        let events = match api.events(&c.id, min, max) {
            Ok(e) => e,
            Err(e) if e == auth::REAUTH => return Err(e),
            Err(_) => continue,
        };
        for ev in events {
            if ev.declined() {
                continue;
            }
            let rems = if ev.use_default_reminders {
                if ev.all_day { vec![] } else { c.default_reminders.clone() }
            } else {
                ev.reminders.clone()
            };
            for r in rems.iter().filter(|r| r.method == "popup") {
                let at = ev.start - Duration::minutes(r.minutes);
                out.push(Due {
                    key: format!("{}|{}|{}|{}", ev.cal_id, ev.id, ev.start.timestamp(), r.minutes),
                    at,
                    title: ev.title_or_default(),
                    body: describe(&ev, settings.use_24h),
                    join: ev.meet.clone(),
                    task: false,
                });
            }
        }
    }
    // timed tasks (times this app remembers; Google doesn't share them)
    let meta = crate::tasks::load_task_meta();
    if meta.values().any(|m| m.minute.is_some()) {
        if let Ok(lists) = api.task_lists() {
            let all: Vec<_> = lists.iter().filter_map(|l| api.tasks(&l.id).ok()).flatten().collect();
            let today = now.date_naive();
            for (list, title, d, minute) in crate::tasks::timed_occurrences(&meta, &all, today, today + Duration::days(1)) {
                let at = crate::model::local_at(d, minute as i64);
                let when = if d == today { "Today" } else { "Tomorrow" };
                out.push(Due {
                    key: format!("task|{list}|{title}|{d}|{minute}"),
                    at,
                    title,
                    body: format!("Task · {when} · {}", crate::model::fmt_time(&at, settings.use_24h)),
                    join: None,
                    task: false,
                });
            }
        }
    }
    out.sort_by_key(|d| d.at);
    Ok(out)
}

fn describe(ev: &Event, h24: bool) -> String {
    let when = if ev.all_day {
        if ev.start_date() == Local::now().date_naive() { "Today".to_string() } else { ev.start.format("%A, %B %-d").to_string() }
    } else {
        let mins = (ev.start - Local::now()).num_minutes();
        let rel = if mins <= 0 {
            "Now".to_string()
        } else if mins < 60 {
            format!("In {mins} min")
        } else if ev.start_date() == Local::now().date_naive() {
            "Today".to_string()
        } else {
            ev.start.format("%a").to_string()
        };
        format!("{rel} · {}", fmt_time_range(&ev.start, &ev.end, h24))
    };
    if ev.location.is_empty() { when } else { format!("{when}\n{}", ev.location) }
}

fn open_app() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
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
        copy_wide(&mut nid.szTip, "Calendar notifications");
        Shell_NotifyIconW(NIM_ADD, &nid);
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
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

fn make_icon() -> HICON {
    let (rgba, w, h) = crate::icon::rgba(64);
    let mut bgra = rgba.clone();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let and_mask = vec![0u8; (w * h / 8) as usize];
    unsafe {
        CreateIcon(GetModuleHandleW(std::ptr::null()), w as i32, h as i32, 1, 32, and_mask.as_ptr(), bgra.as_ptr())
    }
}

fn tick(a: &mut Agent) {
    let settings = Settings::load();
    if !wanted(&settings) {
        unsafe { PostMessageW(a.hwnd, WM_CLOSE, 0, 0) };
        return;
    }
    if let Some(e) = a.shared.error.lock().unwrap().clone() {
        if (e == auth::REAUTH || e == crate::api::NEED_SCOPE) && !a.reauth_shown {
            a.reauth_shown = true;
            let msg = if e == auth::REAUTH {
                "Your Google sign-in expired. Open Calendar to sign in again."
            } else {
                "Open Calendar and click Reconnect so scheduled tasks can be added to Google Tasks."
            };
            notify_user(a, "Calendar", &[msg.to_string()], None, false, &settings);
        }
    }
    let now = Local::now();
    let paused = a.paused_until.is_some_and(|t| Instant::now() < t);
    let created: Vec<Due> = std::mem::take(&mut *a.shared.created.lock().unwrap());
    if !paused {
        a.queue.extend(created);
    }
    let dues = if settings.notifications { a.shared.dues.lock().unwrap().clone() } else { vec![] };
    let mut changed = false;
    for d in dues {
        if d.at <= now && now - d.at < Duration::minutes(15) && !a.fired.contains_key(&d.key) {
            a.fired.insert(d.key.clone(), d.at.timestamp());
            changed = true;
            if !paused {
                a.queue.push_back(d);
            }
        }
    }
    if changed {
        let cutoff = (now - Duration::days(3)).timestamp();
        a.fired.retain(|_, t| *t > cutoff);
        save_fired(&a.fired);
    }
    // one notification per tick, so several at once don't replace each other
    if let Some(d) = a.queue.pop_front() {
        let lines: Vec<String> = d.body.lines().map(String::from).collect();
        notify_user(a, &d.title, &lines, d.join.as_deref(), !d.task, &settings);
    }
}

/// A modern toast (with snooze) if Windows allows it, else a classic tray balloon.
fn notify_user(a: &Agent, title: &str, lines: &[String], join: Option<&str>, reminder: bool, settings: &Settings) {
    let t = crate::toast::Toast { title, lines, join, sound: settings.notify_sound, snooze: settings.snooze_minutes, reminder };
    if crate::toast::show(&t).is_err() {
        unsafe { show_balloon(a.hwnd, a.icon, title, &lines.join("\n"), settings.notify_sound) };
    }
}

/// Creates scheduled tasks in Google Tasks once their time has come.
fn run_schedule(api: &Api, shared: &Shared) {
    let now = Local::now();
    let schedule = crate::tasks::load_schedule();
    for t in schedule {
        let Some(d) = t.due_now(now) else { continue };
        let list = if t.list.is_empty() { "@default".to_string() } else { t.list.clone() };
        match api.insert_task(&list, &t.title, &t.notes, Some(d)) {
            Ok(g) => {
                crate::tasks::set_task_time(&g.list, &g.title, t.minute);
                let at = t.at(d).naive_local();
                crate::tasks::update_schedule(|v| {
                    if let Some(x) = v.iter_mut().find(|x| x.id == t.id) {
                        x.last_created = Some(x.last_created.map_or(at, |p| p.max(at)));
                    }
                });
                let when = if t.minute.is_some() { t.at(d).format("%H:%M").to_string() } else { "Today".into() };
                shared.created.lock().unwrap().push(Due {
                    key: format!("task|{}|{d}", t.id),
                    at: t.at(d),
                    title: t.title.clone(),
                    body: format!("Added to Google Tasks · {when}"),
                    join: None,
                    task: true,
                });
            }
            Err(e) => {
                *shared.error.lock().unwrap() = Some(e);
                return;
            }
        }
    }
}

fn show_menu(hwnd: HWND, paused: bool) {
    unsafe {
        let menu = CreatePopupMenu();
        let items: [(usize, &str); 4] = [
            (CMD_OPEN, "Open Calendar"),
            (CMD_PAUSE, if paused { "Resume notifications" } else { "Pause for 1 hour" }),
            (CMD_SYNC, "Sync now"),
            (CMD_OFF, "Turn off notifications"),
        ];
        for (id, text) in items {
            let t = wide(text);
            AppendMenuW(menu, MF_STRING, id, t.as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let q = wide("Quit until next sign-in");
        AppendMenuW(menu, MF_STRING, CMD_QUIT, q.as_ptr());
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
            WM_TIMER => tick(a),
            WM_TRAY => match (lp & 0xffff) as u32 {
                WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => open_app(),
                WM_CONTEXTMENU | WM_RBUTTONUP => menu = Some(a.paused_until.is_some_and(|t| Instant::now() < t)),
                _ => {}
            },
            WM_COMMAND => match wp & 0xffff {
                CMD_OPEN => open_app(),
                CMD_PAUSE => {
                    let paused = a.paused_until.is_some_and(|t| Instant::now() < t);
                    a.paused_until = if paused { None } else { Some(Instant::now() + std::time::Duration::from_secs(3600)) };
                }
                CMD_SYNC => {
                    let _ = a.wake.send(());
                }
                CMD_OFF => {
                    let mut s = Settings::load();
                    s.notifications = false;
                    s.save();
                    // keeps running (silently) only if scheduled tasks still need adding
                    set_autostart(wanted(&s));
                    unsafe { PostMessageW(hwnd, WM_TIMER, 1, 0) };
                }
                CMD_QUIT => unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                },
                _ => {}
            },
            m if m == a.taskbar_created && m != 0 => unsafe { add_tray(hwnd, a.icon) },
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
    let (Some(client), Some(mut refresh)) = (config::load_client(), auth::stored_refresh_token()) else {
        return;
    };
    crate::toast::register();
    let shared = Arc::new(Shared::default());
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let mut api = Api::new(client.clone(), refresh.clone(), None);
            let mut last_collect: Option<Instant> = None;
            loop {
                // pick up a new sign-in (e.g. after Reconnect in the app)
                if let Some(r) = auth::stored_refresh_token().filter(|r| *r != refresh) {
                    refresh = r;
                    api = Api::new(client.clone(), refresh.clone(), None);
                    *shared.error.lock().unwrap() = None;
                }
                let notifications = Settings::load().notifications;
                if notifications && last_collect.is_none_or(|t| t.elapsed().as_secs() >= 4 * 60) {
                    last_collect = Some(Instant::now());
                    match collect(&api) {
                        Ok(d) => {
                            *shared.dues.lock().unwrap() = d;
                            *shared.error.lock().unwrap() = None;
                        }
                        Err(e) => *shared.error.lock().unwrap() = Some(e),
                    }
                }
                run_schedule(&api, &shared);
                match wake_rx.recv_timeout(std::time::Duration::from_secs(30)) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(()) => last_collect = None,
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
        let icon = make_icon();
        add_tray(hwnd, icon);
        let tc = wide("TaskbarCreated");
        AGENT.with(|cell| {
            *cell.borrow_mut() = Some(Agent {
                hwnd,
                icon,
                shared,
                wake: wake_tx,
                fired: load_fired(),
                queue: VecDeque::new(),
                paused_until: None,
                reauth_shown: false,
                taskbar_created: RegisterWindowMessageW(tc.as_ptr()),
            })
        });
        SetTimer(hwnd, 1, 10_000, None);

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
        let name = wide("gcal-rs-main-window");
        // the handle is deliberately never closed: it lives as long as the process
        let _ = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if GetLastError() == windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS {
            let class = wide("Window Class");
            let title = wide("Calendar");
            let h = FindWindowW(class.as_ptr(), title.as_ptr());
            if !h.is_null() {
                ShowWindow(h, SW_RESTORE);
                SetForegroundWindow(h);
                return false;
            }
        }
        true
    }
}
