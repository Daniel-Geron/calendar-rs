//! "Show this event": a click on the today widget or on a reminder opens the calendar, with the card
//! of that event beside it. The calendar may be open already, so the copy of this program that was
//! just started tells the one with the window what to show, and ends.

use crate::app::{Action, App, Modal};
use crate::auth::{dec, enc};
use crate::config::View;
use crate::model::{EvKey, Event, ym_of};
use crate::popup::wide;
use crate::taskui::{TaskRef, task_ref};
use crate::tasks::TASKS_CAL;
use chrono::NaiveDate;
use egui::{Align, Rect, Response, pos2, vec2};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// An event or a task, and a day it's on.
#[derive(Clone, PartialEq, Debug)]
pub struct Wanted {
    pub key: EvKey,
    pub day: NaiveDate,
}

/// Windows starts this program for links like this (see `toast::register`).
const LINK: &str = "gcalrs:show/";

impl Wanted {
    /// A task that's only known by its name.
    pub fn task(title: &str, day: NaiveDate) -> Wanted {
        Wanted { key: (TASKS_CAL.into(), format!("r||{day}|{title}")), day }
    }

    pub fn link(&self) -> String {
        format!("{LINK}{}/{}/{}", self.day, enc(&self.key.0), enc(&self.key.1))
    }

    /// (Any web page can open such a link. All it does is to show an event, if there is one.)
    pub fn read(link: &str) -> Option<Wanted> {
        let mut parts = link.strip_prefix(LINK)?.splitn(3, '/').map(dec);
        let day = parts.next()?.parse().ok()?;
        Some(Wanted { key: (parts.next()?, parts.next()?), day })
    }
}

thread_local! {
    /// What was asked for last. (All of this is on the main thread.)
    static ASKED: RefCell<Option<Wanted>> = const { RefCell::new(None) };
    /// Tasks were ticked off in the today widget.
    static TICKED: Cell<bool> = const { Cell::new(false) };
    /// The window that shows it.
    static WINDOW: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
}

pub fn want(w: Wanted) {
    ASKED.set(Some(w));
    wake();
}

/// Google Tasks has changed.
pub fn ticked() {
    TICKED.set(true);
    wake();
}

fn wake() {
    if let Some(ctx) = WINDOW.with_borrow(|c| c.clone()) {
        ctx.request_repaint();
    }
}

const CLASS: &str = "gcal-rs-show";
const WM_TICKED: u32 = WM_APP + 1;

/// From now on other copies of this program can tell this one what to show.
pub fn listen(ctx: &egui::Context) -> HWND {
    WINDOW.set(Some(ctx.clone()));
    unsafe {
        let (hinst, class) = (GetModuleHandleW(std::ptr::null()), wide(CLASS));
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), hinst, std::ptr::null())
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COPYDATA {
            let d = &*(lp as *const COPYDATASTRUCT);
            if d.lpData.is_null() || d.cbData > 8192 {
                return 0;
            }
            let text = std::slice::from_raw_parts(d.lpData as *const u8, d.cbData as usize);
            let w = std::str::from_utf8(text).ok().and_then(Wanted::read);
            return w.map(want).is_some() as LRESULT;
        }
        if msg == WM_TICKED {
            ticked();
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn send(h: HWND, w: &Wanted) -> bool {
    let text = w.link();
    let d = COPYDATASTRUCT { dwData: 0, cbData: text.len() as u32, lpData: text.as_ptr() as *mut _ };
    let mut out = 0;
    unsafe { SendMessageTimeoutW(h, WM_COPYDATA, 0, &d as *const _ as LPARAM, SMTO_ABORTIFHUNG, 3000, &mut out) != 0 && out == 1 }
}

/// The copy with the window.
fn find() -> HWND {
    let class = wide(CLASS);
    unsafe { FindWindowExW(HWND_MESSAGE, std::ptr::null_mut(), class.as_ptr(), std::ptr::null()) }
}

/// Tells the copy with the window. (It may just be starting.)
pub fn tell(w: &Wanted) {
    for _ in 0..30 {
        let h = find();
        if !h.is_null() {
            send(h, w);
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Tasks were ticked off in the widget: an open calendar shows that, too.
pub fn tell_about_tasks() {
    if cfg!(test) {
        return; // (the one the user has open stays out of it)
    }
    let h = find();
    if !h.is_null() {
        unsafe { PostMessageW(h, WM_TICKED, 0, 0) };
    }
}

// ------------------------------------------------------------------ in the calendar

/// What's looked for.
pub struct Looking {
    what: Wanted,
    since: Instant,
    /// Since when it's clear which event that is.
    known: Option<Instant>,
    /// Google was asked for what's new, since it wasn't here.
    asked: bool,
}

/// If it isn't in what's shown after this long, its card opens in the middle.
const DRAWN: Duration = Duration::from_millis(400);
/// It couldn't be read in this time: nobody waits for it any more.
const WAIT: Duration = Duration::from_secs(20);

impl App {
    /// Goes to the day of what was asked for. Its card opens when it's drawn there.
    pub fn look_for_wanted(&mut self) {
        if TICKED.take() {
            self.refresh_tasks();
        }
        if let Some(what) = ASKED.take() {
            // (what's just being written stays where it is)
            let written = self.editor.as_ref().is_some_and(|e| e.has_changes())
                || self.quick_typed()
                || self.scope.is_some()
                || !matches!(self.modal, None | Some(Modal::Settings | Modal::Help | Modal::Holidays | Modal::GoTo { .. }));
            if written {
                return self.notify("Close what's open here first to see that event.".into());
            }
            self.close_quick();
            self.close_search();
            (self.editor, self.modal, self.popup, self.day_list) = (None, None, None, None);
            let (a, b) = self.visible_range();
            if self.settings.view == View::Schedule || !(a..=b).contains(&what.day) {
                self.go_to(what.day);
            }
            self.looking = Some(Looking { what, since: Instant::now(), known: None, asked: false });
        }
        let Some(mut l) = self.looking.take() else { return };
        let busy = self.editor.is_some() || self.modal.is_some() || self.scope.is_some() || self.quick.is_some() || self.popup.is_some();
        let (a, b) = self.visible_range();
        if busy || !(a..=b).contains(&l.what.day) || l.known.is_none() && l.since.elapsed() > WAIT {
            return; // (someone went on with something else)
        }
        if let Some(ev) = self.wanted_event(&l.what) {
            l.what.key = ev.key();
            if l.known.get_or_insert_with(Instant::now).elapsed() > DRAWN {
                // it's one of "3 more", on a weekend that isn't shown, or this is the year view
                let c = self.ctx.content_rect().center();
                self.actions.push(Action::Popup(ev.key(), Rect::from_min_size(pos2(c.x - 230.0, c.y - 200.0), vec2(1.0, 1.0))));
                return;
            }
            self.ctx.request_repaint();
        } else if l.what.key.0 != TASKS_CAL && self.loaded.contains(&(l.what.key.0.clone(), ym_of(l.what.day))) {
            // (that month counts as read even if Google couldn't be reached)
            if !l.asked {
                l.asked = true;
                self.refresh();
            } else if !self.offline && !self.missed {
                return self.notify("It isn't in your calendar any more.".into());
            }
        }
        self.looking = Some(l);
    }

    fn wanted_event(&self, w: &Wanted) -> Option<Event> {
        self.find_event(&w.key).or_else(|| {
            // (a task can have got another id since then)
            let Some(TaskRef::Repeat { title, date, .. }) = task_ref(&w.key.1).filter(|_| w.key.0 == TASKS_CAL) else { return None };
            let on_day = self.buckets.get(&(TASKS_CAL.to_string(), ym_of(date)))?;
            on_day.iter().find(|e| e.start_date() == date && e.title_or_default() == title).cloned()
        })
    }

    /// `ev` is drawn at `r`. If it's what's looked for, its card opens there.
    pub fn found_wanted(&mut self, resp: &Response, ev: &Event, r: Rect) {
        if !self.looking.as_ref().is_some_and(|l| l.what.key.0 == ev.cal_id && l.what.key.1 == ev.id) {
            return;
        }
        // (not just its edge: there may be more whole days soon, which push the hours down)
        if resp.interact_rect.height() < r.height().min(60.0) {
            return resp.scroll_to_me_animation(Some(Align::Center), egui::style::ScrollAnimation::none());
        }
        self.actions.push(Action::Popup(ev.key(), resp.interact_rect));
        self.looking = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_events() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        let w = Wanted { key: ("en.jewish#holiday@group.v.calendar.google.com".into(), "abc_20261225T090000Z".into()), day };
        let link = w.link();
        assert_eq!(link, "gcalrs:show/2026-12-25/en.jewish%23holiday%40group.v.calendar.google.com/abc_20261225T090000Z");
        assert_eq!(Wanted::read(&link), Some(w));
        let t = Wanted::task("לקנות חלב 50% / \"a|b\" + c", day);
        assert!(t.link().is_ascii() && !t.link().contains([' ', '"', '|']), "{}", t.link());
        assert_eq!(Wanted::read(&t.link()), Some(t));
        for bad in ["gcalrs:open", "gcalrs:show/", "gcalrs:show/2026-12-25", "gcalrs:show/2026-12-25/a", "gcalrs:show/x/a/b", "--background", ""] {
            assert_eq!(Wanted::read(bad), None, "{bad}");
        }
    }

    #[test]
    fn one_copy_tells_another() {
        let h = listen(&egui::Context::default());
        let w = Wanted { key: ("me@example.com".into(), "לא".into()), day: NaiveDate::from_ymd_opt(2026, 12, 25).unwrap() };
        assert!(!h.is_null() && send(h, &w));
        assert_eq!(ASKED.take(), Some(w));
        // something else that's sent to it
        let d = COPYDATASTRUCT { dwData: 0, cbData: 3, lpData: [0xffu8, 0, 1].as_ptr() as *mut _ };
        assert_eq!(unsafe { SendMessageW(h, WM_COPYDATA, 0, &d as *const _ as LPARAM) }, 0);
        assert!(ASKED.take().is_none() && !TICKED.get());
        unsafe { SendMessageW(h, WM_TICKED, 0, 0) };
        assert!(TICKED.take());
        unsafe { DestroyWindow(h) };
    }
}
