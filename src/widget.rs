//! Today's events in a small window on the desktop (Settings → General, or the tray icon's menu).
//!
//! Like the reminder popups it's a plain Win32 window that the background helper draws with GDI, so
//! it costs next to nothing. It stays where it's dragged, and a click on something in it doesn't take
//! the keyboard focus. Its pin keeps it on top of other windows. Without that they cover it like any
//! other window, except that "Show desktop" (Win+D) leaves it on the screen.

use crate::config::{self, AltCalendar, Settings, ThemePref, Turn};
use crate::handoff::Wanted;
use crate::hebcal;
use crate::model::{self, Event, fmt_duration, fmt_time, fmt_time_range, local_midnight};
use crate::notify;
use crate::popup::{font, is_rtl, line_height, wide};
use crate::tasks::TASKS_CAL;
use crate::taskui::{DONE, TaskRef, task_ref};
use crate::theme::{self, Pal, icon};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate};
use egui::Color32;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// ------------------------------------------------------------------ what's kept about it

/// In a file of its own: the app and its helper both change it.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub on: bool,
    /// It stays on top of other windows.
    pub pinned: bool,
    /// It can't be dragged away.
    pub locked: bool,
    /// Where it was dragged to, in screen pixels: its left edge, and its top (or its bottom, if it's
    /// in the lower half of the screen: it grows away from there).
    pub place: Option<(i32, i32)>,
    pub from_bottom: bool,
    /// Its width, on a screen that isn't scaled.
    pub width: f32,
    /// It was just switched on: it comes in front, so that this can be seen.
    pub show: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { on: false, pinned: false, locked: false, place: None, from_bottom: false, width: 280.0, show: false }
    }
}

const WIDTHS: std::ops::RangeInclusive<f32> = 220.0..=560.0;

impl Saved {
    fn path() -> std::path::PathBuf {
        config::data_dir().join("widget.json")
    }

    pub fn load() -> Saved {
        let v: Saved = config::read_json(&Self::path()).ok().flatten().unwrap_or_default();
        Saved { width: if v.width.is_finite() { v.width.clamp(*WIDTHS.start(), *WIDTHS.end()) } else { 280.0 }, ..v }
    }

    pub fn change(f: impl FnOnce(&mut Saved)) -> Saved {
        let _turn = Turn::wait("widget");
        let mut v = Self::load();
        f(&mut v);
        if let Ok(s) = serde_json::to_string(&v) {
            config::write_atomic(&Self::path(), s);
        }
        v
    }

    /// Switches it on or off. (The helper notices.)
    pub fn switch(on: bool) -> Saved {
        Self::change(|v| (v.on, v.show) = (on, on))
    }
}

// ------------------------------------------------------------------ what it shows

/// Something in the calendar, as much of it as is shown here.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Item {
    pub cal: String,
    pub id: String,
    title: String,
    place: String,
    pub start: DateTime<Local>,
    end: DateTime<Local>,
    long: bool,
    color: [u8; 3],
    join: Option<String>,
    /// A task that's done.
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    birthday: bool,
}

impl Item {
    pub fn new(ev: &Event, color: [u8; 3]) -> Item {
        Item {
            cal: ev.cal_id.clone(),
            id: ev.id.clone(),
            title: ev.title_or_default(),
            place: ev.location.clone(),
            start: ev.start,
            end: ev.end,
            long: ev.is_long(),
            color,
            join: ev.meet.clone().filter(|m| model::is_web_link(m)),
            done: ev.event_type == DONE,
            birthday: ev.birthday(),
        }
    }

    fn last_day(&self) -> NaiveDate {
        if self.end > self.start { (self.end - Duration::nanoseconds(1)).date_naive() } else { self.start.date_naive() }
    }

    pub fn on(&self, d: NaiveDate) -> bool {
        self.start.date_naive() <= d && d <= self.last_day()
    }
}

/// What the helper knows.
pub struct News<'a> {
    pub items: &'a [Item],
    /// When Google last answered.
    pub seen: Option<DateTime<Local>>,
    /// Someone has to sign in again.
    pub signed_out: bool,
    /// What just didn't work.
    pub trouble: Option<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum When {
    /// (or it's done)
    Over,
    /// So much of it is over, in hundredths.
    Now(u8),
    Ahead,
}

#[derive(Clone, PartialEq, Debug)]
struct Row {
    /// Its calendar and its id there.
    key: (String, String),
    /// All day: a bar in its color, like in the calendar.
    long: bool,
    task: bool,
    birthday: bool,
    done: bool,
    /// It can be ticked off here. (Those that wait for their time aren't in Google Tasks yet.)
    ticks: bool,
    color: Color32,
    title: String,
    /// The line under it, or what's at the end of its bar.
    note: String,
    when: When,
    /// The video call, when it's time for that.
    join: Option<String>,
}

/// Everything that's on it.
#[derive(Clone, PartialEq, Debug)]
struct Page {
    day: NaiveDate,
    /// "December", with the date in the other calendar.
    month: String,
    rows: Vec<Row>,
    foot: Option<Foot>,
}

/// The line at the bottom.
#[derive(Clone, PartialEq, Debug)]
struct Foot {
    text: String,
    /// Something has to be done about it.
    urgent: bool,
    /// What it's about.
    event: Option<Wanted>,
}

/// Starts a line that's read from the left, whatever is in it.
const LTR: char = '\u{200e}';

fn page(news: &News, s: &Settings, now: DateTime<Local>, waited: bool) -> Page {
    let day = now.date_naive();
    let h24 = s.use_24h;
    let on = |d: NaiveDate| {
        let shown = |i: &&Item| i.on(d) && s.cal_visible.get(&i.cal) != Some(&false);
        let mut v: Vec<&Item> = news.items.iter().filter(shown).collect();
        v.sort_by_key(|i| (!i.long, i.long && i.cal == TASKS_CAL, i.start, i.end));
        v
    };
    let minutes = |t: Duration| fmt_duration((t.num_seconds() + 59) / 60);
    let today = on(day);
    let next = today.iter().filter(|i| !i.long && !i.done && i.start > now).map(|i| i.start).min();
    let mut rows = vec![];
    for i in &today {
        let task = i.cal == TASKS_CAL;
        let when = match () {
            _ if i.done && !i.long => When::Over,
            _ if i.long || i.start > now => When::Ahead,
            _ if task => When::Ahead, // (it isn't over until it's done)
            _ if i.end <= now => When::Over,
            _ => When::Now(((now - i.start).num_seconds() * 100 / (i.end - i.start).num_seconds().max(1)) as u8),
        };
        let (from, days) = (i.start.date_naive(), (i.last_day() - i.start.date_naive()).num_days() + 1);
        let hours = match when {
            _ if i.long => if days > 1 { format!("Day {} of {days}", (day - from).num_days() + 1) } else { String::new() },
            When::Now(_) => format!("Until {}", fmt_time(&i.end, h24)),
            _ if task || i.end <= i.start => fmt_time(&i.start, h24),
            _ => fmt_time_range(&i.start, &i.end, h24),
        };
        let wait = match when {
            When::Now(_) => format!("{} left", minutes(i.end - now)),
            When::Ahead if !i.long && Some(i.start) == next && i.start - now <= Duration::hours(12) => format!("in {}", minutes(i.start - now)),
            _ => String::new(),
        };
        let place = if i.long || when == When::Over { "" } else { i.place.lines().next().unwrap_or_default().trim() };
        let parts: Vec<&str> = [hours.as_str(), wait.as_str(), place].into_iter().filter(|p| !p.is_empty()).collect();
        let soon = matches!(when, When::Now(_)) || i.start > now && i.start - now <= Duration::minutes(15);
        rows.push(Row {
            key: (i.cal.clone(), i.id.clone()),
            long: i.long,
            task,
            birthday: i.birthday,
            done: i.done,
            ticks: task && matches!(task_ref(&i.id), Some(TaskRef::Google { .. })),
            color: model::rgb(i.color),
            title: i.title.trim().to_string(),
            note: format!("{LTR}{}", parts.join(" · ")),
            when,
            join: i.join.clone().filter(|_| soon && !i.long),
        });
    }

    let old = news.seen.filter(|t| now - *t > Duration::minutes(30));
    let says = |text: String| Some(Foot { text, urgent: false, event: None });
    let foot = match news.seen {
        _ if news.signed_out => Some(Foot { text: "Sign in again to see what's new".into(), urgent: true, event: None }),
        _ if news.trouble.is_some() => news.trouble.map(|t| Foot { text: t.into(), urgent: true, event: None }),
        None if waited => says("No connection".into()),
        None if news.items.is_empty() => says("Loading…".into()),
        _ if old.is_some() => old.and_then(|t| says(format!("Last updated {}", if t.date_naive() == day { fmt_time(&t, h24) } else { model::short_day(t.date_naive()) }))),
        // nothing more today: what's first tomorrow
        _ if !today.iter().any(|i| !i.long && i.cal != TASKS_CAL && i.end > now) => {
            let tomorrow = day + Duration::days(1);
            let first = on(tomorrow).into_iter().find(|i| !i.long && i.start >= local_midnight(tomorrow));
            first.map(|i| Foot {
                text: format!("{LTR}Tomorrow {} · {}", fmt_time(&i.start, h24), i.title.trim()),
                urgent: false,
                event: Some(Wanted { key: (i.cal.clone(), i.id.clone()), day: tomorrow }),
            })
        }
        _ => None,
    };
    let mut month = day.format("%B").to_string();
    if s.alt_calendar != AltCalendar::Off {
        month = format!("{LTR}{month} · {}", hebcal::from_gregorian(day).short(s.alt_calendar == AltCalendar::Hebrew));
    }
    Page { day, month, rows, foot }
}

// ------------------------------------------------------------------ drawing

/// A picture to draw on: with GDI, and with round shapes that have smooth edges, which GDI hasn't.
struct Pic {
    hdc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
    /// Only what's in here is drawn.
    clip: RECT,
}

fn rc(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}

fn colorref(c: Color32) -> u32 {
    c.r() as u32 | (c.g() as u32) << 8 | (c.b() as u32) << 16
}

impl Pic {
    fn new(w: i32, h: i32) -> Option<Pic> {
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bmp.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old = SelectObject(hdc, bmp);
            SetBkMode(hdc, TRANSPARENT as _);
            Some(Pic { hdc, bmp, old, bits: bits as *mut u32, w, h, clip: rc(0, 0, w, h) })
        }
    }

    fn clip_to(&mut self, r: RECT) {
        self.clip = rc(r.left.max(0), r.top.max(0), r.right.min(self.w), r.bottom.min(self.h));
        unsafe {
            SelectClipRgn(self.hdc, std::ptr::null_mut());
            IntersectClipRect(self.hdc, r.left, r.top, r.right, r.bottom);
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize)
        }
    }

    /// Draws `c` wherever `cover` (from 0 to 1) says, for the middle of each pixel in `r`.
    fn shape(&mut self, r: RECT, c: Color32, cover: impl Fn(f32, f32) -> f32) {
        let (clip, w) = (self.clip, self.w);
        let px = self.pixels();
        for y in r.top.max(clip.top)..r.bottom.min(clip.bottom) {
            for x in r.left.max(clip.left)..r.right.min(clip.right) {
                let a = cover(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    let p = &mut px[(y * w + x) as usize];
                    let was = Color32::from_rgb((*p >> 16) as u8, (*p >> 8) as u8, *p as u8);
                    let new = theme::mix(was, c, a);
                    *p = (new.r() as u32) << 16 | (new.g() as u32) << 8 | new.b() as u32;
                }
            }
        }
    }

    fn round(&mut self, r: RECT, radius: f32, c: Color32) {
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let (hw, hh) = ((r.right - r.left) as f32 / 2.0, (r.bottom - r.top) as f32 / 2.0);
        let radius = radius.min(hw).min(hh);
        self.shape(r, c, |x, y| {
            let (qx, qy) = ((x - cx).abs() - hw + radius, (y - cy).abs() - hh + radius);
            0.5 - (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius)
        });
    }

    fn ring(&mut self, x: f32, y: f32, radius: f32, thick: f32, c: Color32) {
        let r = rc((x - radius - thick) as i32, (y - radius - thick) as i32, (x + radius + thick) as i32 + 2, (y + radius + thick) as i32 + 2);
        self.shape(r, c, |px, py| 0.5 - (((px - x).hypot(py - y) - radius).abs() - thick / 2.0));
    }

    /// A check mark, as big as fits into a circle around `x`,`y`.
    fn check(&mut self, (x, y): (f32, f32), radius: f32, thick: f32, c: Color32) {
        let at = |a: f32, b: f32| (x + a * radius, y + b * radius);
        let (a, b, d) = (at(-0.5, 0.02), at(-0.13, 0.4), at(0.52, -0.36));
        let far = |(px, py): (f32, f32), (ax, ay): (f32, f32), (bx, by): (f32, f32)| {
            let (vx, vy) = (bx - ax, by - ay);
            let t = (((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            (px - ax - t * vx).hypot(py - ay - t * vy)
        };
        let r = rc((x - radius) as i32 - 1, (y - radius) as i32 - 1, (x + radius) as i32 + 2, (y + radius) as i32 + 2);
        self.shape(r, c, |px, py| 0.5 + thick / 2.0 - far((px, py), a, b).min(far((px, py), b, d)));
    }

    /// One icon or number, in the middle of `r`.
    fn centered(&self, f: HFONT, c: Color32, t: &str, r: RECT) {
        let (w, mut r) = (wide(t), r);
        unsafe {
            SelectObject(self.hdc, f);
            SetTextColor(self.hdc, colorref(c));
            DrawTextW(self.hdc, w.as_ptr(), -1, &mut r, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX | DT_NOCLIP);
        }
    }

    /// A line of text, cut off with "…" if there's no room for it.
    fn line(&self, f: HFONT, c: Color32, t: &str, r: RECT, right: bool) {
        let (w, mut r) = (wide(t), r);
        let rtl = is_rtl(t) && !t.starts_with(LTR);
        let way = if rtl { DT_RTLREADING } else { 0 } | if right { DT_RIGHT } else { DT_LEFT };
        unsafe {
            SelectObject(self.hdc, f);
            SetTextColor(self.hdc, colorref(c));
            DrawTextW(self.hdc, w.as_ptr(), -1, &mut r, way | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
    }

    /// Text that's `size` big (see `text_size`). A Hebrew one is at the left too, beside its mark, but
    /// its lines begin at the right end of the longest one.
    fn text(&self, f: HFONT, c: Color32, t: &str, (x, y): (i32, i32), size: (i32, i32)) {
        let w = wide(t);
        let mut r = rc(x, y, x + size.0, y + size.1);
        let way = if is_rtl(t) { DT_RTLREADING | DT_RIGHT } else { DT_LEFT };
        unsafe {
            SelectObject(self.hdc, f);
            SetTextColor(self.hdc, colorref(c));
            DrawTextW(self.hdc, w.as_ptr(), -1, &mut r, way | DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
    }
}

impl Drop for Pic {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.hdc);
        }
    }
}

struct Fonts {
    day: HFONT,
    head: HFONT,
    title: HFONT,
    /// The same, with a line through it.
    struck: HFONT,
    small: HFONT,
    icons: HFONT,
    /// ...with the birthday cake in it.
    symbols: HFONT,
    close: HFONT,
}

fn struck(f: HFONT) -> HFONT {
    unsafe {
        let mut l: LOGFONTW = std::mem::zeroed();
        GetObjectW(f, std::mem::size_of::<LOGFONTW>() as i32, &mut l as *mut _ as *mut _);
        l.lfStrikeOut = 1;
        CreateFontIndirectW(&l)
    }
}

impl Fonts {
    fn new(s: f32) -> Fonts {
        let title = font(13.0 * s, 600, "Segoe UI");
        Fonts {
            day: font(16.0 * s, 600, "Segoe UI"),
            head: font(15.0 * s, 600, "Segoe UI"),
            title,
            struck: struck(title),
            small: font(12.0 * s, 400, "Segoe UI"),
            icons: font(13.0 * s, 400, "Segoe MDL2 Assets"),
            symbols: font(13.0 * s, 400, "Segoe UI Symbol"),
            close: font(10.0 * s, 400, "Segoe MDL2 Assets"),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.day, self.head, self.title, self.struck, self.small, self.icons, self.symbols, self.close] {
            unsafe { DeleteObject(f) };
        }
    }
}

/// How wide and high a text is in at most `rows` lines.
fn text_size(hdc: HDC, f: HFONT, t: &str, width: i32, rows: i32) -> (i32, i32) {
    let lh = line_height(hdc, f);
    let w = wide(t);
    let mut r = rc(0, 0, width.max(1), 0);
    unsafe {
        SelectObject(hdc, f);
        DrawTextW(hdc, w.as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    }
    // (cut off: then it needs all the width)
    if r.bottom > lh * rows { (width, lh * rows) } else { (r.right.min(width), r.bottom.max(lh)) }
}

/// What the mouse is on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Row(usize),
    Join(usize),
    /// A task's circle.
    Tick(usize),
    Day,
    Pin,
    Close,
    Foot,
    Left,
    Right,
}

/// Where a row is, counted from the top of the list.
#[derive(Clone, Default, Debug)]
struct Spot {
    top: i32,
    bottom: i32,
    title: (i32, i32),
}

/// Where everything is.
#[derive(Clone, Default)]
struct Laid {
    /// Its size.
    w: i32,
    h: i32,
    /// From where to where the list goes, and how high all of it is.
    list: (i32, i32),
    all: i32,
    spots: Vec<Spot>,
}

/// All that's needed to draw it.
struct Look {
    page: Page,
    pal: Pal,
    pinned: bool,
    /// Its place and its size stay.
    locked: bool,
    s: f32,
    fonts: Fonts,
    laid: Laid,
    scroll: i32,
    hover: Option<Hit>,
    inside: bool,
}

const PAD: f32 = 14.0;

impl Look {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    /// It's on a screen with this scaling now.
    fn rescale(&mut self, s: f32) {
        if self.s != s {
            (self.s, self.fonts) = (s, Fonts::new(s));
        }
    }

    /// Finds out where everything goes. `most`: how high it may be.
    fn lay(&mut self, width: f32, most: i32) {
        let w = self.px(width);
        let (x, right) = (self.px(PAD + 14.0), w - self.px(PAD));
        let mut spots = vec![];
        let mut y = 0;
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            let small = line_height(hdc, self.fonts.small);
            for (i, r) in self.page.rows.iter().enumerate() {
                if r.long {
                    let h = self.px(23.0);
                    spots.push(Spot { top: y, bottom: y + h, title: (0, 0) });
                    y += h + self.px(if self.page.rows.get(i + 1).is_some_and(|n| n.long) { 3.0 } else { 7.0 });
                    continue;
                }
                let room = right - x - if r.join.is_some() { self.px(30.0) } else { 0 };
                let title = text_size(hdc, self.fonts.title, &r.title, room, 2);
                let more = if matches!(r.when, When::Now(_)) { self.px(8.0) } else { 0 };
                let h = self.px(5.0) + title.1 + small + more + self.px(6.0);
                spots.push(Spot { top: y, bottom: y + h, title });
                y += h + self.px(1.0);
            }
            DeleteDC(hdc);
        }
        if spots.is_empty() {
            y = self.px(34.0);
        }
        let top = self.px(57.0);
        let below = self.px(if self.page.foot.is_some() { 32.0 } else { 9.0 });
        let h = (top + y + below).min(most.max(top + below + self.px(60.0)));
        self.laid = Laid { w, h, list: (top, h - below), all: y, spots };
        self.scroll = self.scroll.clamp(0, self.most_scroll());
    }

    fn most_scroll(&self) -> i32 {
        (self.laid.all - (self.laid.list.1 - self.laid.list.0)).max(0)
    }

    /// Scrolls to what's on now, or comes next.
    fn to_now(&mut self) {
        let first = self.page.rows.iter().position(|r| !r.long && r.when != When::Over);
        let all_over = self.page.rows.iter().any(|r| r.when == When::Over);
        self.scroll = match first {
            Some(i) if i > 0 => (self.laid.spots[i].top - self.px(4.0)).clamp(0, self.most_scroll()),
            None if all_over => self.most_scroll(),
            _ => 0,
        };
    }

    fn row_rect(&self, i: usize) -> RECT {
        let (y, s) = (self.laid.list.0 - self.scroll, &self.laid.spots[i]);
        rc(self.px(6.0), y + s.top, self.laid.w - self.px(6.0), y + s.bottom)
    }

    fn join_rect(&self, i: usize) -> RECT {
        let (r, n) = (self.row_rect(i), self.px(26.0));
        rc(r.right - self.px(4.0) - n, r.top + self.px(6.0), r.right - self.px(4.0), r.top + self.px(6.0) + n)
    }

    /// Where a task's circle can be clicked: all that's beside its title.
    fn tick_rect(&self, i: usize) -> RECT {
        let (r, row) = (self.row_rect(i), &self.page.rows[i]);
        let n = self.px(if row.long { 28.0 } else { PAD + 6.0 });
        if row.long && is_rtl(&row.title) { RECT { left: r.right - n, ..r } } else { RECT { right: r.left + n, ..r } }
    }

    fn button_rect(&self, b: Hit) -> RECT {
        let (n, right) = (self.px(26.0), self.laid.w - self.px(9.0));
        let right = if b == Hit::Close { right } else { right - n };
        rc(right - n, self.px(10.0), right, self.px(10.0) + n)
    }

    fn day_rect(&self) -> RECT {
        rc(self.px(8.0), self.px(8.0), self.button_rect(Hit::Pin).left - self.px(4.0), self.px(50.0))
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let within = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        let edge = self.px(5.0);
        if !self.locked && (x < edge || x >= self.laid.w - edge) {
            return Some(if x < edge { Hit::Left } else { Hit::Right });
        }
        if let Some(b) = [Hit::Pin, Hit::Close].into_iter().find(|b| within(self.button_rect(*b))) {
            return Some(b);
        }
        if y >= self.laid.list.0 && y < self.laid.list.1 {
            let i = (0..self.laid.spots.len()).find(|i| within(self.row_rect(*i)))?;
            let row = &self.page.rows[i];
            return Some(match () {
                _ if row.join.is_some() && within(self.join_rect(i)) => Hit::Join(i),
                _ if row.ticks && within(self.tick_rect(i)) => Hit::Tick(i),
                _ => Hit::Row(i),
            });
        }
        if y >= self.laid.list.1 {
            return self.page.foot.as_ref().filter(|f| f.urgent || f.event.is_some()).map(|_| Hit::Foot);
        }
        within(self.day_rect()).then_some(Hit::Day)
    }

    fn paint(&self, pic: &mut Pic) {
        let (pal, f, w) = (&self.pal, &self.fonts, self.laid.w);
        let px = |v: f32| self.px(v);
        pic.clip_to(rc(0, 0, w, self.laid.h));
        pic.shape(rc(0, 0, w, self.laid.h), pal.bg, |_, _| 1.0);

        // ---- the day
        if self.hover == Some(Hit::Day) {
            pic.round(self.day_rect(), 8.0 * self.s, pal.hover);
        }
        let ball = rc(px(PAD), px(12.0), px(PAD) + px(34.0), px(12.0) + px(34.0));
        pic.round(ball, 17.0 * self.s, pal.accent);
        pic.centered(f.day, pal.on_accent, &self.page.day.day().to_string(), ball);
        let left = ball.right + px(10.0);
        let right = self.day_rect().right;
        pic.line(f.head, pal.text, &self.page.day.format("%A").to_string(), rc(left, px(11.0), right, px(30.0)), false);
        // (what a button does is said there, too)
        let under = match self.hover {
            Some(Hit::Pin) if self.pinned => "Don't keep it on top",
            Some(Hit::Pin) => "Keep it on top",
            Some(Hit::Close) => "Hide it",
            Some(Hit::Day) => "Open the calendar",
            Some(Hit::Tick(i)) if self.page.rows.get(i).is_some_and(|r| r.done) => "Mark uncompleted",
            Some(Hit::Tick(_)) => "Mark completed",
            _ => &self.page.month,
        };
        pic.line(f.small, pal.dim, under, rc(left, px(29.0), right, px(47.0)), false);
        for (b, ic, font, shown, c) in [
            (Hit::Pin, if self.pinned { icon::PINNED } else { icon::UNPINNED }, f.icons, self.inside || self.pinned, if self.pinned { pal.accent } else { pal.dim }),
            (Hit::Close, "\u{E8BB}", f.close, self.inside, pal.dim),
        ] {
            let r = self.button_rect(b);
            if self.hover == Some(b) {
                pic.round(r, 13.0 * self.s, pal.hover);
            }
            if shown {
                pic.centered(font, c, ic, r);
            }
        }

        // ---- the list
        let (top, bottom) = self.laid.list;
        pic.clip_to(rc(0, top, w, bottom));
        for i in 0..self.page.rows.len() {
            let r = self.row_rect(i);
            if r.bottom > top && r.top < bottom {
                self.paint_row(pic, i, r);
            }
        }
        if self.page.rows.is_empty() {
            pic.line(f.small, pal.dim, "Nothing on your calendar today", rc(px(PAD), top, w - px(PAD), top + px(26.0)), false);
        }
        // (how far it's scrolled)
        let most = self.most_scroll();
        if most > 0 && self.inside {
            let room = (bottom - top) as f32;
            let h = (room * room / self.laid.all as f32).max(24.0 * self.s);
            let y = top as f32 + (room - h) * self.scroll as f32 / most as f32;
            pic.round(rc(w - px(4.0), y as i32, w - px(1.0), (y + h) as i32), 2.0 * self.s, theme::mix(pal.bg, pal.dim, 0.6));
        }
        pic.clip_to(rc(0, 0, w, self.laid.h));
        if let Some(foot) = &self.page.foot {
            let (y, end) = (bottom + px(4.0), self.laid.h - px(3.0));
            pic.shape(rc(px(PAD), y, w - px(PAD), y + px(1.0).max(1)), pal.line, |_, _| 1.0);
            if self.hover == Some(Hit::Foot) {
                pic.round(rc(px(6.0), y + px(3.0), w - px(6.0), end - px(1.0)), 7.0 * self.s, pal.hover);
            }
            let c = if foot.urgent { pal.danger } else { pal.dim };
            pic.line(f.small, c, &foot.text, rc(px(PAD), y, w - px(PAD), end), false);
        }
    }

    /// A task's circle, in this color: ticked if it's done. When the mouse is on it: what a click does.
    fn circle(&self, pic: &mut Pic, i: usize, at: (f32, f32), c: Color32, back: Color32) {
        let (s, (x, y)) = (self.s, at);
        let disc = |pic: &mut Pic, r: f32, c: Color32| pic.ring(x, y, r / 2.0, r, c);
        if self.hover == Some(Hit::Tick(i)) {
            disc(pic, 7.5 * s, self.pal.bg);
            pic.check(at, 6.0 * s, 1.5 * s, self.pal.accent);
        } else if self.page.rows[i].done {
            disc(pic, 5.4 * s, c);
            pic.check(at, 5.0 * s, 1.2 * s, back);
        } else {
            pic.ring(x, y, 4.6 * s, 1.3 * s, c);
        }
    }

    fn paint_row(&self, pic: &mut Pic, i: usize, r: RECT) {
        let (pal, f, row) = (&self.pal, &self.fonts, &self.page.rows[i]);
        let px = |v: f32| self.px(v);
        let hover = matches!(self.hover, Some(Hit::Row(n) | Hit::Join(n) | Hit::Tick(n)) if n == i);
        let rtl = is_rtl(&row.title);
        let title_font = if row.done { f.struck } else { f.title };
        if row.long {
            let bar = rc(r.left + px(5.0), r.top, r.right - px(5.0), r.bottom);
            let color = if row.done { theme::mix(row.color, pal.bg, 0.35) } else { row.color };
            let fill = if hover { theme::mix(color, pal.text, 0.12) } else { color };
            pic.round(bar, 5.0 * self.s, fill);
            let c = theme::on_color(color);
            let mut t = rc(bar.left + px(8.0), bar.top, bar.right - px(8.0), bar.bottom - px(1.0));
            // (in a bar a Hebrew title is at the right, like in the calendar)
            if row.task || row.birthday {
                let x = if rtl { t.right - px(5.0) } else { t.left + px(5.0) };
                if row.task {
                    self.circle(pic, i, (x as f32, (bar.top + bar.bottom) as f32 / 2.0), c, fill);
                } else {
                    pic.centered(f.symbols, c, icon::CAKE, rc(x - px(9.0), bar.top, x + px(9.0), bar.bottom));
                }
                if rtl { t.right -= px(16.0) } else { t.left += px(16.0) }
            }
            let note = row.note.trim_start_matches(LTR);
            if !note.is_empty() {
                let n = text_size(pic.hdc, f.small, note, bar.right, 1).0;
                pic.line(f.small, theme::mix(fill, c, 0.85), note, t, !rtl);
                if rtl { t.left += n + px(8.0) } else { t.right -= n + px(8.0) }
            }
            pic.line(title_font, c, &row.title, t, rtl);
            return;
        }
        let over = row.when == When::Over;
        let faint = |c: Color32| if over { theme::mix(c, pal.bg, 0.5) } else { c };
        let now = if let When::Now(n) = row.when { Some(n) } else { None };
        let back = match (now, hover) {
            (Some(_), h) => Some(theme::mix(pal.bg, row.color, if h { 0.24 } else { 0.14 })),
            (None, true) => Some(pal.hover),
            _ => None,
        };
        if let Some(c) = back {
            pic.round(r, 8.0 * self.s, c);
        }
        let mark = r.left + px(PAD - 6.0);
        let title = self.laid.spots[i].title;
        let small = line_height(pic.hdc, f.small);
        let y = r.top + px(5.0);
        if row.task {
            let lh = line_height(pic.hdc, f.title) as f32;
            self.circle(pic, i, (mark as f32 + 4.4 * self.s, y as f32 + lh / 2.0 + 0.5 * self.s), faint(row.color), back.unwrap_or(pal.bg));
        } else {
            pic.round(rc(mark, y + px(1.0), mark + px(4.0), y + title.1 + small), 2.0 * self.s, faint(row.color));
        }
        let x = mark + px(14.0);
        let right = r.right - px(PAD - 6.0);
        let end = if row.join.is_some() { self.join_rect(i).left - px(4.0) } else { right };
        pic.text(title_font, faint(pal.text), &row.title, (x, y), title);
        let c = if now.is_some() { theme::mix(pal.text, pal.dim, 0.35) } else { faint(pal.dim) };
        pic.line(f.small, c, &row.note, rc(x, y + title.1, end, y + title.1 + small), false);
        if let Some(n) = now {
            // (how much of it is over)
            let track = rc(x, y + title.1 + small + px(4.0), right, y + title.1 + small + px(7.0));
            let back = back.unwrap_or(pal.bg);
            pic.round(track, 2.0 * self.s, theme::mix(back, row.color, 0.3));
            let done = (track.right - track.left) * n as i32 / 100;
            pic.round(RECT { right: track.left + done.max(px(3.0)), ..track }, 2.0 * self.s, row.color);
        }
        if row.join.is_some() {
            let j = self.join_rect(i);
            let on = self.hover == Some(Hit::Join(i));
            pic.round(j, 13.0 * self.s, if on { pal.accent } else { theme::mix(back.unwrap_or(pal.bg), pal.accent, 0.16) });
            pic.centered(f.icons, if on { pal.on_accent } else { pal.accent }, icon::VIDEO, j);
        }
    }
}

// ------------------------------------------------------------------ the window

const CLASS: &str = "gcal-rs-widget";
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Looks at which windows are in front of it: a few times after their order changed, and now and
/// then while it's pinned (something may go full screen).
const TIMER_FRONT: usize = 1;
const TIMER_PINNED: usize = 2;

/// The mouse button is down on it.
struct Press {
    hit: Option<Hit>,
    at: POINT,
    /// Where the window was.
    from: RECT,
    moved: bool,
}

struct Widget {
    hwnd: HWND,
    saved: Saved,
    look: Look,
    opened: Instant,
    press: Option<Press>,
    /// When it was last scrolled by hand.
    scrolled: Option<Instant>,
    /// The desktop is in front of the windows (Win+D), and this in front of that.
    raised: bool,
    /// It's behind an app that fills the screen.
    behind: bool,
    looks_left: u32,
    hooks: [HWINEVENTHOOK; 2],
}

thread_local! {
    static OPEN: RefCell<Option<Widget>> = const { RefCell::new(None) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

/// (None if there's none, or it's just being changed: moving a window calls its procedure.)
fn with<R>(f: impl FnOnce(&mut Widget) -> R) -> Option<R> {
    OPEN.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

struct Screen {
    all: RECT,
    /// Without the taskbar.
    work: RECT,
    s: f32,
}

fn screen_at(r: &RECT) -> Screen {
    unsafe {
        let mon = MonitorFromRect(r, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Screen { all: mi.rcMonitor, work: mi.rcWork, s: dx as f32 / 96.0 }
    }
}

fn dark(s: &Settings) -> bool {
    match s.theme {
        ThemePref::System => crate::popup::system_dark(),
        ThemePref::Light => false,
        ThemePref::Dark => true,
    }
}

/// The screen it belongs on: the one its corner is on. (Not the one most of it is on: how big it is
/// depends on the screen, so that could go back and forth.)
fn home(saved: &Saved) -> Screen {
    let (x, y) = match saved.place {
        Some((x, y)) => (x, if saved.from_bottom { y - 1 } else { y }),
        None => (0, 0), // (the main one)
    };
    screen_at(&rc(x, y, x + 1, y + 1))
}

/// Moves a window of this size so that all of it is on the screen.
fn fit(work: &RECT, (x, y): (i32, i32), w: i32, h: i32) -> (i32, i32) {
    (x.min(work.right - w).max(work.left), y.min(work.bottom - h).max(work.top))
}

/// Where a window of this size goes on that screen.
fn placed(saved: &Saved, sc: &Screen, w: i32, h: i32) -> (i32, i32) {
    let at = match saved.place {
        Some((x, y)) => (x, if saved.from_bottom { y - h } else { y }),
        // the top right corner (below what's in the title bar of a window there)
        None => (sc.work.right - w - (24.0 * sc.s) as i32, sc.work.top + (72.0 * sc.s) as i32),
    };
    fit(&sc.work, at, w, h)
}

fn most_high(work: &RECT) -> i32 {
    (work.bottom - work.top) * 7 / 10
}

/// Shows, changes or closes it. Called every few seconds, and whenever there's something new.
pub fn update(news: &News, s: &Settings) {
    let saved = Saved::load();
    if !saved.on {
        return close();
    }
    let now = model::right_now();
    let pal = theme::pal(dark(s));
    let Some(waited) = with(|w| w.opened.elapsed().as_secs() > 60) else {
        if OPEN.with(|w| w.try_borrow().is_ok_and(|w| w.is_none())) {
            open(saved, page(news, s, now, false), pal);
        }
        return;
    };
    let page = page(news, s, now, waited);
    let Some((changed, sized, show)) = with(|w| {
        let l = &mut w.look;
        let sized = l.page != page;
        if let Some(p) = &mut w.press
            && matches!(p.hit, Some(Hit::Row(_) | Hit::Join(_) | Hit::Tick(_)))
            && l.page.rows.iter().map(|r| &r.key).ne(page.rows.iter().map(|r| &r.key))
        {
            p.hit = None; // (something else is under the mouse now)
        }
        let changed = sized || l.pal.dark != pal.dark;
        (l.page, l.pal) = (page, pal);
        (changed, sized, saved.show)
    }) else {
        return;
    };
    if sized {
        settle(true);
    } else if changed {
        redraw();
    }
    if show {
        come_in_front();
    }
}

fn open(saved: Saved, page: Page, pal: Pal) {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS);
        if !REGISTERED.with(|r| r.replace(true)) {
            let wc = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
        }
        let sc = home(&saved);
        let mut look = Look { page, pal, pinned: saved.pinned, locked: saved.locked, s: sc.s, fonts: Fonts::new(sc.s), laid: Laid::default(), scroll: 0, hover: None, inside: false };
        look.lay(saved.width, most_high(&sc.work));
        look.to_now();
        let (x, y) = placed(&saved, &sc, look.laid.w, look.laid.h);
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if saved.pinned { WS_EX_TOPMOST } else { 0 };
        let title = wide("Today");
        let hwnd = CreateWindowExW(ex, class.as_ptr(), title.as_ptr(), WS_POPUP, x, y, look.laid.w, look.laid.h, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if hwnd.is_null() {
            return;
        }
        // Windows 11's round corners; and it stays when the mouse "peeks" at the desktop
        for (what, v) in [(33, 2u32), (12, 1)] {
            DwmSetWindowAttribute(hwnd, what, &v as *const u32 as *const _, 4);
        }
        let hooks = [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_REORDER]
            .map(|e| SetWinEventHook(e, e, std::ptr::null_mut(), Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
        let (pinned, show) = (saved.pinned, saved.show);
        let w = Widget { hwnd, saved, look, opened: Instant::now(), press: None, scrolled: None, raised: false, behind: false, looks_left: 0, hooks };
        OPEN.with(|o| *o.borrow_mut() = Some(w));
        border(hwnd, &pal);
        if show {
            come_in_front();
        } else if !pinned {
            to_the_desktop(hwnd); // (it was there before, so it isn't what someone waits for)
        }
        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, STAY | SWP_NOZORDER | SWP_SHOWWINDOW);
        watch_pinned(hwnd, pinned);
    }
}

pub fn close() {
    // (outside of `with`: this calls the window's procedure)
    if let Some(h) = with(|w| w.hwnd) {
        unsafe { DestroyWindow(h) };
    }
}

fn border(hwnd: HWND, pal: &Pal) {
    let c = colorref(pal.line);
    unsafe { DwmSetWindowAttribute(hwnd, 34, &c as *const u32 as *const _, 4) };
}

fn watch_pinned(hwnd: HWND, on: bool) {
    unsafe {
        if on {
            SetTimer(hwnd, TIMER_PINNED, 2000, None);
        } else {
            KillTimer(hwnd, TIMER_PINNED);
        }
    }
}

fn redraw() {
    if let Some((h, pal)) = with(|w| (w.hwnd, w.look.pal)) {
        border(h, &pal);
        unsafe { InvalidateRect(h, std::ptr::null(), 0) };
    }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = rc(0, 0, 0, 0);
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

/// Lays it out again, gives the window its new size, and draws it. `now`: it also scrolls to what's
/// on now, unless someone is looking at something else in it.
fn settle(now: bool) {
    let Some((hwnd, r)) = with(|w| {
        let was = window_rect(w.hwnd);
        // (while it's dragged it stays under the mouse, and `drag` knows how big it has to be)
        let dragged = w.press.as_ref().is_some_and(|p| p.moved);
        let sc = if dragged { screen_at(&was) } else { home(&w.saved) };
        if !dragged {
            w.look.rescale(sc.s);
        }
        w.look.lay(w.saved.width, most_high(&sc.work));
        if now && !w.look.inside && w.scrolled.is_none_or(|t| t.elapsed().as_secs() > 120) {
            w.look.to_now();
        }
        let (wd, h) = (w.look.laid.w, w.look.laid.h);
        let (x, y) = if dragged { (was.left, was.top) } else { placed(&w.saved, &sc, wd, h) };
        (w.hwnd, rc(x, y, wd, h))
    }) else {
        return;
    };
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right, r.bottom, SWP_NOZORDER | SWP_NOACTIVATE) };
    redraw();
}

// ---- in front of or behind other windows

const STAY: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;

/// In front of every other window, until another one is chosen. (Going through "always on top" works
/// for a program in the background, too.)
fn come_in_front() {
    let Some((hwnd, pinned)) = with(|w| {
        w.raised = false;
        (w.hwnd, w.saved.pinned)
    }) else {
        return;
    };
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, STAY);
        if !pinned {
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, STAY);
        }
    }
    if Saved::load().show {
        Saved::change(|v| v.show = false);
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// One of the desktop's own windows.
fn is_desktop(h: HWND) -> bool {
    !h.is_null() && is_desktop_class(&class_of(h))
}

fn is_desktop_class(c: &str) -> bool {
    matches!(c, "Progman" | "WorkerW")
}

/// All windows from `h` on, toward the front or the back. (Not forever: their order can change
/// meanwhile.)
fn all_from(h: HWND, way: GET_WINDOW_CMD) -> impl Iterator<Item = HWND> {
    let real = |h: HWND| Some(h).filter(|h| !h.is_null());
    std::iter::successors(real(h), move |h| real(unsafe { GetWindow(*h, way) })).take(5000)
}

fn is_above(h: HWND, us: HWND) -> bool {
    all_from(us, GW_HWNDPREV).skip(1).any(|x| x == h)
}

/// It's really on the screen. (Most windows only exist.)
fn shown(h: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        IsWindowVisible(h) != 0 && IsIconic(h) == 0 && {
            DwmGetWindowAttribute(h, 14, &mut cloaked as *mut u32 as *mut _, 4);
            cloaked == 0
        }
    }
}

/// The windows on the screen from `h` on, from the front to the back.
fn windows_from(h: HWND) -> impl Iterator<Item = HWND> {
    all_from(h, GW_HWNDNEXT).filter(|h| shown(*h))
}

/// The desktop, and whether it's in front of the windows: "Show desktop" (Win+D) brings it there.
fn desktop(us: HWND) -> Option<(HWND, bool)> {
    let d = windows_from(unsafe { GetTopWindow(std::ptr::null_mut()) }).find(|h| is_desktop(*h))?;
    Some((d, windows_from(d).any(|h| h != us && !is_desktop(h))))
}

/// In front of the others until one of them is clicked. (For that it has to be the chosen window: a
/// click on one that's chosen already doesn't bring that in front of anything.)
fn choose() {
    let Some(hwnd) = with(|w| w.hwnd) else { return };
    if let Some((d, true)) = desktop(hwnd)
        && is_desktop(unsafe { GetForegroundWindow() })
    {
        // (it stays with the desktop. If it was chosen, the next Win+D wouldn't bring the windows back.)
        right_above(hwnd, d, HWND_NOTOPMOST);
        with(|w| w.raised = true);
        return;
    }
    come_in_front();
    unsafe { SetForegroundWindow(hwnd) };
}

/// Right in front of this window, and behind all that were in front of it. (Windows doesn't let us
/// next to one of a program that runs as administrator: then it goes to `or`.)
fn right_above(hwnd: HWND, h: HWND, or: HWND) {
    unsafe {
        let mut above = GetWindow(h, GW_HWNDPREV);
        if above == hwnd {
            return;
        }
        let topmost = |x: HWND| GetWindowLongPtrW(x, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0;
        if !above.is_null() && topmost(above) {
            above = std::ptr::null_mut();
        }
        if SetWindowPos(hwnd, if above.is_null() { HWND_NOTOPMOST } else { above }, 0, 0, 0, 0, STAY) == 0 {
            SetWindowPos(hwnd, or, 0, 0, 0, 0, STAY);
        }
    }
}

fn to_the_desktop(hwnd: HWND) {
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        unsafe { SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, STAY) };
    } else {
        right_above(hwnd, shell, HWND_BOTTOM);
    }
}

/// Another window, as far as `full_screen` is interested in it.
#[derive(Clone)]
struct Other {
    class: String,
    r: RECT,
    style: u32,
    ex: u32,
}

impl Other {
    fn new(h: HWND) -> Other {
        let long = |i| unsafe { GetWindowLongPtrW(h, i) as u32 };
        Other { class: class_of(h), r: window_rect(h), style: long(GWL_STYLE), ex: long(GWL_EXSTYLE) }
    }
}

/// Whether an app fills this whole screen: a game, a film, a presentation. (Someone may work on
/// another screen meanwhile, so that isn't always the chosen window.)
fn full_screen(all: &RECT, front_to_back: impl Iterator<Item = Other>) -> bool {
    for o in front_to_back {
        if is_desktop_class(&o.class) {
            return false;
        }
        // what lies over the windows doesn't count (the taskbar, hints, tools to draw on the
        // screen), and neither do Start and what Alt+Tab shows
        let over = o.ex & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT) != 0;
        if over || matches!(o.class.as_str(), "Windows.UI.Core.CoreWindow" | "XamlExplorerHostIslandWindow") {
            continue;
        }
        let r = &o.r;
        if r.left <= all.left && r.top <= all.top && r.right >= all.right && r.bottom >= all.bottom {
            // (where there's no taskbar, a maximized window does that, too)
            return !(o.style & WS_MAXIMIZE != 0 && (o.style & WS_CAPTION == WS_CAPTION || o.style & WS_THICKFRAME != 0));
        }
        // an ordinary window in front of it (more than the edge of one on the next screen)
        let (w, h) = (r.right.min(all.right) - r.left.max(all.left), r.bottom.min(all.bottom) - r.top.max(all.top));
        if o.ex & WS_EX_TOPMOST == 0 && w > 40 && h > 40 {
            return false;
        }
    }
    false
}

/// Something else is in front now.
fn look_at_front() {
    let Some((hwnd, pinned, raised, behind)) = with(|w| (w.hwnd, w.saved.pinned, w.raised, w.behind)) else { return };
    if pinned {
        let others = windows_from(unsafe { GetTopWindow(std::ptr::null_mut()) }).filter(|h| *h != hwnd).map(Other::new);
        let full = full_screen(&screen_at(&window_rect(hwnd)).all, others);
        if full != behind {
            unsafe { SetWindowPos(hwnd, if full { HWND_BOTTOM } else { HWND_TOPMOST }, 0, 0, 0, 0, STAY) };
            with(|w| w.behind = full);
        }
        return;
    }
    let Some((d, up)) = desktop(hwnd) else { return };
    if is_above(d, hwnd) {
        right_above(hwnd, d, HWND_NOTOPMOST);
    } else if raised && !up {
        // the other windows are back, and it was behind them
        to_the_desktop(hwnd);
    }
    with(|w| w.raised = up);
}

/// Another window was chosen, or their order changed. (That's all that happens when the desktop was
/// chosen already, and "Show desktop" brings it in front of this one.)
unsafe extern "system" fn on_event(_: HWINEVENTHOOK, what: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    let order = what == EVENT_OBJECT_REORDER;
    if order && h != unsafe { GetDesktopWindow() } {
        return; // (of something in a window)
    }
    // (the desktop comes up a moment after it was chosen, and goes down a moment after a window was)
    let next = with(|w| {
        let looking = w.looks_left > 0;
        w.looks_left = w.looks_left.max(if order { 1 } else { 10 });
        (w.hwnd, looking)
    });
    // (if their order changes all the time, the next look is soon enough)
    if let Some((hwnd, looking)) = next
        && !(order && looking)
    {
        look_at_front();
        unsafe { SetTimer(hwnd, TIMER_FRONT, 100, None) };
    }
}

// ---- what clicks do

fn pin(on: bool) {
    let saved = Saved::change(|v| v.pinned = on);
    let Some(hwnd) = with(|w| {
        (w.look.pinned, w.behind, w.raised) = (on, false, false);
        w.saved = saved;
        w.hwnd
    }) else {
        return;
    };
    unsafe { SetWindowPos(hwnd, if on { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, STAY) };
    if !on {
        choose();
    }
    watch_pinned(hwnd, on);
    redraw();
}

fn hide() {
    Saved::switch(false);
    close();
    notify::tell_agent(); // (perhaps nothing else needs it)
}

fn act(hit: Hit) {
    let row = |i: usize| with(|w| w.look.page.rows.get(i).cloned()).flatten();
    match hit {
        Hit::Row(i) => {
            let day = with(|w| w.look.page.day);
            if let (Some(r), Some(day)) = (row(i), day) {
                notify::open_app(Some(&Wanted { key: r.key, day }));
            }
        }
        Hit::Join(i) => {
            if let Some(link) = row(i).and_then(|r| r.join) {
                model::open_web(&link);
            }
        }
        Hit::Tick(i) => {
            if let Some(r) = row(i) {
                notify::tick_off(&r.key.1, !r.done);
            }
        }
        Hit::Day => notify::open_app(None),
        Hit::Foot => notify::open_app(with(|w| w.look.page.foot.clone()).flatten().and_then(|f| f.event).as_ref()),
        Hit::Pin => pin(!Saved::load().pinned),
        Hit::Close => hide(),
        Hit::Left | Hit::Right => {}
    }
}

fn menu(hwnd: HWND) {
    const OPEN_IT: i32 = 1;
    const PIN: i32 = 2;
    const LOCK: i32 = 3;
    const HIDE: i32 = 4;
    let saved = Saved::load();
    let cmd = unsafe {
        let m = CreatePopupMenu();
        let add = |id: i32, t: &str, on: bool| AppendMenuW(m, if on { MF_CHECKED } else { MF_STRING }, id as usize, wide(t).as_ptr());
        add(OPEN_IT, "Open Calendar", false);
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        add(PIN, "Keep on top", saved.pinned);
        add(LOCK, "Lock its place", saved.locked);
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        add(HIDE, "Hide this", false);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // the menu needs the focus to close with a click elsewhere. After that it goes back.
        let before = GetForegroundWindow();
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
        DestroyMenu(m);
        if GetForegroundWindow() == hwnd && !before.is_null() {
            SetForegroundWindow(before);
        }
        cmd
    };
    match cmd {
        OPEN_IT => notify::open_app(None),
        PIN => pin(!saved.pinned),
        LOCK => {
            let saved = Saved::change(|v| v.locked ^= true);
            with(|w| {
                w.look.locked = saved.locked;
                w.saved = saved;
            });
        }
        HIDE => hide(),
        _ => {}
    }
}

/// Where the edge that was at `from` goes when all is `by` times as big, and what's under the mouse
/// (`at`) stays there.
fn scaled_from(at: i32, from: i32, by: f32) -> i32 {
    at - ((at - from) as f32 * by).round() as i32
}

/// The mouse moved to `at` (on the screen) with its button down.
fn drag(at: POINT) {
    enum Do {
        Raise,
        Move(HWND, i32, i32),
        Size(HWND),
    }
    let far = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    let what = with(|w| {
        let mut v = vec![];
        let (locked, pinned) = (w.look.locked, w.look.pinned);
        let Some(p) = &mut w.press else { return v };
        let (dx, dy) = (at.x - p.at.x, at.y - p.at.y);
        let edge = matches!(p.hit, Some(Hit::Left | Hit::Right));
        if !p.moved && !locked && (dx.abs() > far.0 || dy.abs() > far.1) {
            p.moved = true;
            if !pinned {
                v.push(Do::Raise);
            }
        }
        if !p.moved {
            return v;
        }
        if edge {
            let wide = p.from.right - p.from.left + if p.hit == Some(Hit::Left) { -dx } else { dx };
            w.saved.width = (wide as f32 / w.look.s).clamp(*WIDTHS.start(), *WIDTHS.end());
            v.push(Do::Size(w.hwnd));
        } else {
            // onto a screen with another scale: it's as big as it has to be there
            let s = screen_at(&rc(at.x, at.y, at.x + 1, at.y + 1)).s;
            if s != w.look.s {
                (p.from.left, p.from.top) = (scaled_from(p.at.x, p.from.left, s / w.look.s), scaled_from(p.at.y, p.from.top, s / w.look.s));
                w.look.rescale(s);
                v.push(Do::Size(w.hwnd));
            }
            v.push(Do::Move(w.hwnd, p.from.left + dx, p.from.top + dy));
        }
        v
    });
    for d in what.unwrap_or_default() {
        match d {
            Do::Raise => choose(),
            Do::Move(h, x, y) => {
                unsafe { SetWindowPos(h, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
            }
            Do::Size(h) => {
                settle(false);
                // (from its left edge: the right one stays)
                let left = with(|w| w.press.as_ref().filter(|p| p.hit == Some(Hit::Left)).map(|p| (p.from.right - w.look.laid.w, p.from.top))).flatten();
                if let Some((x, y)) = left {
                    unsafe { SetWindowPos(h, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
                }
            }
        }
    }
}

/// The button is up again, on this.
fn drop_it(on: Option<Hit>) {
    let Some(p) = with(|w| w.press.take()).flatten() else { return };
    if !p.moved {
        if let Some(h) = on.filter(|_| on == p.hit) {
            act(h);
        }
        return;
    }
    // the screen most of it is on is where it belongs from now on
    let Some((place, low, width)) = with(|w| {
        let r = window_rect(w.hwnd);
        let sc = screen_at(&r);
        w.look.rescale(sc.s);
        w.look.lay(w.saved.width, most_high(&sc.work));
        let (wd, h) = (w.look.laid.w, w.look.laid.h);
        let (x, y) = fit(&sc.work, (r.left, r.top), wd, h);
        let low = 2 * y + h > sc.work.top + sc.work.bottom;
        ((x, if low { y + h } else { y }), low, w.saved.width)
    }) else {
        return;
    };
    let saved = Saved::change(|v| (v.place, v.from_bottom, v.width) = (Some(place), low, width));
    with(|w| w.saved = saved);
    settle(false);
}

fn point(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                with(|w| {
                    if let Some(mut pic) = Pic::new(w.look.laid.w, w.look.laid.h) {
                        w.look.paint(&mut pic);
                        BitBlt(hdc, 0, 0, pic.w, pic.h, pic.hdc, 0, 0, SRCCOPY);
                    }
                });
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_SETCURSOR if (lp & 0xffff) as u32 == HTCLIENT => {
                let c = match with(|w| w.look.hover).flatten() {
                    Some(Hit::Left | Hit::Right) => IDC_SIZEWE,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                };
                SetCursor(LoadCursorW(std::ptr::null_mut(), c));
                return 1;
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                let Some((held, changed, track)) = with(|w| {
                    if w.press.is_some() {
                        return (true, false, false);
                    }
                    let hit = w.look.hit(x, y);
                    let track = !std::mem::replace(&mut w.look.inside, true);
                    (false, std::mem::replace(&mut w.look.hover, hit) != hit || track, track)
                }) else {
                    return 0;
                };
                if held {
                    let mut pt = POINT { x, y };
                    ClientToScreen(hwnd, &mut pt);
                    drag(pt);
                }
                if track {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    TrackMouseEvent(&mut t);
                }
                if changed {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                return 0;
            }
            WM_MOUSELEAVE => {
                with(|w| (w.look.inside, w.look.hover) = (false, None));
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                let mut at = POINT { x, y };
                ClientToScreen(hwnd, &mut at);
                with(|w| w.press = Some(Press { hit: w.look.hit(x, y), at, from: window_rect(hwnd), moved: false }));
                SetCapture(hwnd);
                return 0;
            }
            WM_LBUTTONUP => {
                let (x, y) = point(lp);
                drop_it(with(|w| w.look.hit(x, y)).flatten());
                ReleaseCapture();
                return 0;
            }
            // (something else has taken the mouse)
            WM_CAPTURECHANGED => {
                drop_it(None);
                return 0;
            }
            WM_RBUTTONUP => {
                menu(hwnd);
                return 0;
            }
            WM_MOUSEWHEEL => {
                let by = ((wp >> 16) & 0xffff) as i16 as f32 / 120.0;
                let moved = with(|w| {
                    let to = (w.look.scroll - (by * 52.0 * w.look.s).round() as i32).clamp(0, w.look.most_scroll());
                    w.scrolled = Some(Instant::now());
                    std::mem::replace(&mut w.look.scroll, to) != to
                });
                if moved == Some(true) {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                return 0;
            }
            WM_DPICHANGED => {
                // (while it's dragged, `drag` does this)
                if with(|w| w.press.is_none()) == Some(true) {
                    settle(false);
                }
                return 0;
            }
            WM_DISPLAYCHANGE => settle(false),
            WM_SETTINGCHANGE if wp == SPI_SETWORKAREA as usize => settle(false),
            WM_TIMER => {
                let left = with(|w| {
                    w.looks_left = w.looks_left.saturating_sub((wp == TIMER_FRONT) as u32);
                    w.looks_left
                });
                if left == Some(0) {
                    KillTimer(hwnd, TIMER_FRONT);
                }
                look_at_front();
                return 0;
            }
            // (it's switched off in its menu)
            WM_CLOSE => return 0,
            WM_DESTROY => {
                if let Some(w) = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take())) {
                    for h in w.hooks {
                        UnhookWinEvent(h);
                    }
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::birthdays::BIRTHDAYS_CAL;
    use crate::model::local_at;

    fn day(n: i64) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 25).unwrap() + Duration::days(n)
    }
    /// `h`:`m` on that Friday (or later, after 24:00).
    fn at(h: i64, m: i64) -> DateTime<Local> {
        local_at(day(0), h * 60 + m)
    }
    fn item(cal: &str, title: &str, start: DateTime<Local>, end: DateTime<Local>) -> Item {
        let color = match cal {
            "work" => [0xd5, 0x00, 0x00],
            "family" => [0xf6, 0xbf, 0x26],
            BIRTHDAYS_CAL => [0x33, 0xb6, 0x79],
            TASKS_CAL => [0x1a, 0x73, 0xe8],
            _ => [0x03, 0x9b, 0xe5],
        };
        let id = if cal == TASKS_CAL { format!("t|l|{title}") } else { title.into() };
        Item { cal: cal.into(), id, title: title.into(), place: String::new(), start, end, long: end - start >= Duration::hours(24), color, join: None, done: false, birthday: cal == BIRTHDAYS_CAL }
    }
    fn ordinary_day() -> Vec<Item> {
        let mut v = vec![
            item("me", "Gym", at(7, 0), at(8, 0)),
            item("work", "Weekly planning with the whole design team about the next release", at(9, 0), at(10, 30)),
            item("work", "1:1 with Sam", at(11, 0), at(11, 30)),
            item("me", "ארוחת צהריים עם דני", at(12, 30), at(13, 30)),
            item(TASKS_CAL, "Buy milk", at(18, 0), at(18, 30)),
            item("family", "Holiday in Eilat", at(-24, 0), at(48, 0)),
            item(TASKS_CAL, "Pay the rent", at(0, 0), at(24, 0)),
            item("me", "Dentist", at(33, 15), at(34, 0)),
        ];
        v[1].place = "Room 4\n2nd floor".into();
        v[2].join = Some("https://meet.google.com/abc-defg-hij".into());
        v[3].place = "קפה גן סיפור".into();
        v
    }
    fn news(items: &[Item]) -> News<'_> {
        News { items, seen: Some(at(0, 0)), signed_out: false, trouble: None }
    }
    /// Everything it says at that time. (Google has just answered.)
    fn says(items: &[Item], now: DateTime<Local>, s: &Settings) -> Vec<String> {
        let p = page(&News { seen: Some(now), ..news(items) }, s, now, true);
        let line = |r: &Row| {
            let mark = match (r.when, r.long, r.task) {
                (_, true, true) if r.done => "[x]".to_string(),
                _ if r.done => "x".into(),
                (When::Over, ..) => "-".into(),
                (When::Now(n), ..) => format!("{n}%"),
                (_, true, true) => "[o]".into(),
                (_, true, _) => "[]".into(),
                (_, _, true) => "o".into(),
                _ => "|".into(),
            };
            let join = if r.join.is_some() { " (Join)" } else { "" };
            format!("{mark} {}: {}{join}", r.title, r.note.trim_start_matches(LTR))
        };
        p.rows.iter().map(line).chain(p.foot.map(|f| format!("> {}", f.text.trim_start_matches(LTR)))).collect()
    }

    #[test]
    fn what_it_says() {
        let (v, s) = (ordinary_day(), Settings::default());
        let long = "Weekly planning with the whole design team about the next release";
        assert_eq!(
            says(&v, at(9, 27), &s),
            [
                "[] Holiday in Eilat: Day 2 of 3",
                "[o] Pay the rent: ",
                "- Gym: 07:00 – 08:00",
                &format!("30% {long}: Until 10:30 · 1 hr 3 mins left · Room 4"),
                "| 1:1 with Sam: 11:00 – 11:30 · in 1 hr 33 mins",
                "| ארוחת צהריים עם דני: 12:30 – 13:30 · קפה גן סיפור",
                "o Buy milk: 18:00",
            ]
        );
        // the call is about to start, and a minute isn't over until it's over
        let call = |h, m| says(&v, at(h, m), &s)[4].clone();
        assert_eq!(call(10, 44), "| 1:1 with Sam: 11:00 – 11:30 · in 16 mins");
        assert_eq!(call(10, 45), "| 1:1 with Sam: 11:00 – 11:30 · in 15 mins (Join)");
        assert_eq!(says(&v, at(11, 0) - Duration::seconds(5), &s)[4], "| 1:1 with Sam: 11:00 – 11:30 · in 1 min (Join)");
        assert_eq!(call(11, 0), "0% 1:1 with Sam: Until 11:30 · 30 mins left (Join)");
        assert_eq!(call(11, 30), "- 1:1 with Sam: 11:00 – 11:30");
        // nothing more but a task, which isn't over until it's done: also what's first tomorrow
        let evening = says(&v, at(18, 20), &s);
        assert_eq!(evening[5..], ["- ארוחת צהריים עם דני: 12:30 – 13:30", "o Buy milk: 18:00", "> Tomorrow 09:15 · Dentist"][..]);
        // the next day
        assert_eq!(says(&v, at(24, 0), &s), ["[] Holiday in Eilat: Day 3 of 3", "| Dentist: 09:15 – 10:00 · in 9 hrs 15 mins"]);
        // the other clock
        assert_eq!(says(&v, at(8, 30), &Settings { use_24h: false, ..s.clone() })[4], "| 1:1 with Sam: 11 – 11:30am");
        // a calendar that's hidden, and the tasks
        let hidden = Settings { cal_visible: [("work".to_string(), false), (TASKS_CAL.to_string(), false), ("me".into(), true)].into(), ..s };
        assert_eq!(says(&v, at(9, 27), &hidden), ["[] Holiday in Eilat: Day 2 of 3", "- Gym: 07:00 – 08:00", "| ארוחת צהריים עם דני: 12:30 – 13:30 · in 3 hrs 3 mins · קפה גן סיפור"]);
    }

    /// Tasks that are done stay where they are.
    #[test]
    fn tasks_that_are_done() {
        let (mut v, s) = (ordinary_day(), Settings::default());
        (v[4].done, v[6].done) = (true, true);
        let said = says(&v, at(13, 45), &s);
        assert_eq!([&said[1], &said[6]], ["[x] Pay the rent: ", "x Buy milk: 18:00"]);
        // it isn't what comes next, and it isn't over while it isn't done
        v.push(item(TASKS_CAL, "Bread", at(19, 0), at(19, 30)));
        assert_eq!(says(&v, at(13, 45), &s)[6..], ["x Buy milk: 18:00", "o Bread: 19:00 · in 5 hrs 15 mins", "> Tomorrow 09:15 · Dentist"][..]);
        // the list begins with what's still to do
        let mut l = look(&v, at(20, 0), &s, 1.0, 280.0);
        l.lay(280.0, 250);
        l.to_now();
        assert_eq!(l.scroll, l.most_scroll());
        let mut l = look(&[v[6].clone()], at(20, 0), &s, 1.0, 280.0);
        l.to_now();
        assert_eq!(l.scroll, 0);
    }

    #[test]
    fn over_midnight_and_without_a_length() {
        let s = Settings::default();
        let v = vec![item("me", "Night shift", at(-2, 0), at(6, 0)), item("me", "Party", at(22, 0), at(26, 0)), item("me", "Call the bank", at(10, 0), at(10, 0))];
        assert_eq!(says(&v, at(5, 0), &s), ["87% Night shift: Until 06:00 · 1 hr left", "| Call the bank: 10:00 · in 5 hrs", "| Party: 22:00 – 02:00"]);
        assert_eq!(says(&v, at(23, 0), &s), ["- Night shift: 22:00 – 06:00", "- Call the bank: 10:00", "25% Party: Until 02:00 · 3 hrs left"]);
        assert_eq!(says(&v, at(25, 0), &s), ["75% Party: Until 02:00 · 1 hr left"]);
        // one that ends at midnight isn't there the next day
        let v = vec![item("me", "Film", at(22, 0), at(24, 0))];
        assert!(says(&v, at(24, 0), &s).is_empty() && says(&v, at(23, 59), &s).len() == 1);
    }

    #[test]
    fn what_stands_at_the_bottom() {
        let (v, s, now) = (ordinary_day(), Settings::default(), at(9, 0));
        let foot = |items: &[Item], seen: Option<DateTime<Local>>, signed_out: bool, waited: bool| page(&News { items, seen, signed_out, trouble: None }, &s, now, waited).foot;
        let said = |t: &str, urgent: bool| Some(Foot { text: t.to_string(), urgent, event: None });
        assert_eq!(foot(&v, Some(at(8, 45)), false, true), None);
        // just started
        assert_eq!(foot(&[], None, false, false), said("Loading…", false));
        assert_eq!(foot(&v, None, false, false), None);
        assert_eq!(foot(&v, None, false, true), said("No connection", false));
        // there's been no connection for a while
        assert_eq!(foot(&v, Some(at(8, 15)), false, true), said("Last updated 08:15", false));
        assert_eq!(foot(&v, Some(at(-3, 0)), false, true), said("Last updated Dec 24", false));
        assert_eq!(foot(&v, Some(at(8, 59)), true, true), said("Sign in again to see what's new", true));
        // something didn't work
        let trouble = |signed_out| page(&News { trouble: Some("No connection, so that isn't saved"), signed_out, ..news(&v) }, &s, now, true).foot;
        assert_eq!([trouble(false), trouble(true)], [said("No connection, so that isn't saved", true), said("Sign in again to see what's new", true)]);
        // what's first tomorrow (a click opens it)
        let evening = page(&News { seen: Some(at(20, 0)), ..news(&v) }, &s, at(20, 0), true).foot.unwrap();
        assert_eq!((evening.text.as_str(), evening.urgent), ("\u{200e}Tomorrow 09:15 · Dentist", false));
        assert_eq!(evening.event, Some(Wanted { key: ("me".into(), "Dentist".into()), day: day(1) }));
        // the Hebrew date
        let month = |alt| page(&news(&v), &Settings { alt_calendar: alt, ..Settings::default() }, now, true).month;
        assert_eq!([month(AltCalendar::Off), month(AltCalendar::HebrewLatin)], ["December".to_string(), format!("{LTR}December · 15 Tevet")]);
    }

    #[test]
    fn what_becomes_an_item() {
        let mut ev = Event { id: "e".into(), cal_id: "c".into(), title: " ".into(), start: at(9, 0), end: at(10, 0), meet: Some("file:///C:/x.exe".into()), ..Default::default() };
        let i = Item::new(&ev, [1, 2, 3]);
        assert_eq!((i.title.as_str(), i.long, i.join.is_none(), i.color), ("(No title)", false, true, [1, 2, 3]));
        ev.end = at(34, 0);
        assert!(Item::new(&ev, [0; 3]).long && Item::new(&ev, [0; 3]).on(day(1)) && !Item::new(&ev, [0; 3]).on(day(2)));
        // it's kept in a file
        let v = ordinary_day();
        let back: Vec<Item> = serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn whats_kept_about_it() {
        assert!(!Saved::load().on);
        Saved::switch(true);
        let v = Saved::change(|v| (v.place, v.from_bottom, v.width, v.pinned) = (Some((-1200, 900)), true, 340.0, true));
        assert_eq!((Saved::load(), v.on, v.show), (v.clone(), true, true));
        assert!(!Saved::switch(false).on && Saved::load().place == Some((-1200, 900)));
        // something nobody could use
        let path = config::data_dir().join("widget.json");
        for (text, width) in [(r#"{"on":true,"width":1e9}"#, 560.0), (r#"{"on":true,"width":-3}"#, 220.0), (r#"{"on":true,"new":1}"#, 280.0)] {
            std::fs::write(&path, text).unwrap();
            assert_eq!((Saved::load().on, Saved::load().width), (true, width), "{text}");
        }
        std::fs::write(&path, "nonsense").unwrap();
        assert_eq!(Saved::load(), Saved::default());
    }

    fn look(items: &[Item], now: DateTime<Local>, s: &Settings, scale: f32, width: f32) -> Look {
        let page = page(&News { seen: Some(now), ..news(items) }, s, now, true);
        let mut l = Look { page, pal: theme::pal(dark(s)), pinned: false, locked: false, s: scale, fonts: Fonts::new(scale), laid: Laid::default(), scroll: 0, hover: None, inside: false };
        l.lay(width, 2000);
        l
    }

    #[test]
    fn where_the_mouse_is() {
        let s = Settings::default();
        let mut l = look(&ordinary_day(), at(10, 50), &s, 1.5, 280.0);
        let mid = |r: RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let hit = |l: &Look, r: RECT| l.hit(mid(r).0, mid(r).1);
        assert_eq!((l.laid.w, l.most_scroll(), l.laid.spots.len()), (420, 0, 7));
        for i in 0..7 {
            assert_eq!(hit(&l, l.row_rect(i)), Some(Hit::Row(i)));
        }
        assert_eq!(hit(&l, l.join_rect(4)), Some(Hit::Join(4)));
        assert_eq!(hit(&l, l.join_rect(5)), Some(Hit::Row(5)), "that one has no call");
        assert_eq!([hit(&l, l.button_rect(Hit::Pin)), hit(&l, l.button_rect(Hit::Close)), hit(&l, l.day_rect())], [Some(Hit::Pin), Some(Hit::Close), Some(Hit::Day)]);
        assert_eq!([l.hit(2, 100), l.hit(l.laid.w - 1, 100), l.hit(200, l.laid.h - 3)], [Some(Hit::Left), Some(Hit::Right), None]);
        l.locked = true;
        assert_eq!(l.hit(2, 100), None);
        // the circles of tasks: at the right in a bar with a Hebrew title, and only if it's in Google Tasks
        let x = |l: &Look, i: usize, x: f32| l.hit(l.px(x), mid(l.row_rect(i)).1);
        assert_eq!([x(&l, 1, 24.0), x(&l, 1, 40.0), x(&l, 6, 18.0), x(&l, 6, 40.0), x(&l, 0, 24.0), x(&l, 2, 18.0)], [Some(Hit::Tick(1)), Some(Hit::Row(1)), Some(Hit::Tick(6)), Some(Hit::Row(6)), Some(Hit::Row(0)), Some(Hit::Row(2))]);
        let mut tasks = vec![item(TASKS_CAL, "לשלם שכר דירה", at(0, 0), at(24, 0)), item(TASKS_CAL, "לקנות חלב", at(18, 0), at(18, 30)), item(TASKS_CAL, "It waits", at(19, 0), at(19, 30))];
        tasks[2].id = "s|abc|2026-12-25".into();
        let l3 = look(&tasks, at(10, 50), &s, 1.5, 280.0);
        assert_eq!([x(&l3, 0, 24.0), x(&l3, 0, 256.0), x(&l3, 1, 18.0), x(&l3, 1, 256.0), x(&l3, 2, 18.0)], [Some(Hit::Row(0)), Some(Hit::Tick(0)), Some(Hit::Tick(1)), Some(Hit::Row(1)), Some(Hit::Row(2))]);
        // the line at the bottom: what's first tomorrow, and what nobody can do anything about
        let mut l2 = look(&ordinary_day(), at(20, 0), &s, 1.5, 280.0);
        assert_eq!(l2.hit(200, l2.laid.h - 20), Some(Hit::Foot));
        l2.page.foot = Some(Foot { text: "No connection".into(), urgent: false, event: None });
        assert_eq!(l2.hit(200, l2.laid.h - 20), None);
        // everything is one below the other
        for w in l.laid.spots.windows(2) {
            assert!(w[0].bottom > w[0].top && w[1].top >= w[0].bottom);
        }

        // more than it has room for: it begins with what's on now
        let many: Vec<Item> = (0..20).map(|i| item("me", &format!("Class {i}"), at(6, i * 45), at(6, i * 45 + 40))).collect();
        let mut l = look(&many, at(13, 40), &s, 1.0, 280.0);
        let whole = l.laid.h;
        l.lay(280.0, 400);
        l.to_now();
        assert!(l.laid.h == 400 && whole > 800 && l.most_scroll() == whole - 400, "{whole}");
        assert_eq!(hit(&l, RECT { bottom: l.row_rect(10).top + 9, ..l.row_rect(10) }), Some(Hit::Row(10)));
        assert!(l.row_rect(10).top >= l.laid.list.0 && l.row_rect(10).top < l.laid.list.0 + 10);
        // (what's scrolled away isn't under the header)
        assert_eq!((l.hit(100, 30), l.hit(100, 54)), (Some(Hit::Day), None));
        let mut l = look(&many, at(23, 0), &s, 1.0, 280.0);
        l.lay(280.0, 400);
        l.to_now();
        assert_eq!(l.scroll, l.most_scroll(), "all of it is over");
        l.scroll = 9999;
        l.lay(280.0, 5000);
        assert_eq!(l.scroll, 0);
    }

    #[test]
    fn it_stays_on_the_screen() {
        // (the screen's own size is whatever it is here)
        let work = screen_at(&rc(0, 0, 1, 1)).work;
        for place in [None, Some((0, 0)), Some((-99_999, 50)), Some((99_999, 99_999)), Some((work.right - 5, work.bottom - 5))] {
            for from_bottom in [false, true] {
                let saved = Saved { place, from_bottom, ..Default::default() };
                let sc = home(&saved);
                let ((x, y), w) = (placed(&saved, &sc, 300, 400), sc.work);
                assert!(x >= w.left && x + 300 <= w.right && y >= w.top && y + 400 <= w.bottom, "{place:?} {from_bottom}: {x},{y}");
            }
        }
        // in the lower half it grows upward
        let saved = Saved { place: Some((work.left + 50, work.bottom - 20)), from_bottom: true, ..Default::default() };
        let sc = home(&saved);
        assert_eq!([placed(&saved, &sc, 300, 200).1, placed(&saved, &sc, 300, 400).1], [work.bottom - 220, work.bottom - 420]);
        // two screens side by side, the right one with a scale of 150 %
        let (a, b) = (rc(0, 0, 1920, 1032), rc(1920, 0, 4480, 1392));
        assert_eq!([fit(&a, (1800, 900), 280, 400), fit(&b, (1800, 900), 420, 600)], [(1640, 632), (1920, 792)]);
        assert_eq!([fit(&a, (-50, -9), 280, 400), fit(&b, (9999, 9999), 420, 600)], [(0, 0), (4060, 792)]);
    }

    /// Something full screen covers it although it's pinned.
    #[test]
    fn what_fills_the_screen() {
        let other = |class: &str, r: RECT, style: u32, ex: u32| Other { class: class.into(), r, style, ex };
        let (left, right) = (rc(0, 0, 2560, 1440), rc(2560, 0, 5120, 1440));
        let desktop = other("Progman", rc(-1080, 0, 5120, 2001), WS_POPUP, WS_EX_TOOLWINDOW);
        let taskbar = other("Shell_TrayWnd", rc(0, 1400, 2560, 1440), WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW);
        let film = other("MozillaWindowClass", left, WS_POPUP, 0);
        let notes = |x: i32| other("Notepad", rc(x + 300, 300, x + 900, 800), WS_OVERLAPPEDWINDOW, 0);
        let big = |x: i32, style: u32| other("App", rc(x - 8, -8, x + 2568, 1448), WS_MAXIMIZE | style, 0);
        // on the left screen, and on the right one
        let full = |v: &[&Other]| [left, right].map(|s| full_screen(&s, v.iter().map(|o| (*o).clone()).chain([desktop.clone()])));
        assert_eq!(full(&[]), [false, false]);
        assert_eq!(full(&[&taskbar, &notes(0), &notes(2560)]), [false, false]);
        assert_eq!(full(&[&film, &taskbar, &notes(0), &notes(2560)]), [true, false]);
        // someone goes on with something else: on the other screen, or in front of the film
        assert_eq!(full(&[&taskbar, &notes(2560), &film]), [true, false]);
        assert_eq!(full(&[&taskbar, &notes(0), &film]), [false, false]);
        assert_eq!(full(&[&big(2560, WS_OVERLAPPEDWINDOW), &film]), [true, false], "its edge is on the left screen");
        // the desktop comes up
        assert_eq!(full(&[&desktop, &film]), [false, false]);
        // a screen without a taskbar, with a maximized window; a game can be "maximized" as well
        assert_eq!([full(&[&big(0, WS_OVERLAPPEDWINDOW)]), full(&[&big(0, WS_POPUP | WS_THICKFRAME)]), full(&[&big(0, WS_POPUP)])], [[false, false], [false, false], [true, false]]);
        // what lies over them: a tool to draw on the screen, a small player, Start
        for (over, ex) in [(other("ink", left, WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED), 1), (other("Player", rc(2000, 1000, 2500, 1300), WS_POPUP, WS_EX_TOPMOST), 2), (other("Windows.UI.Core.CoreWindow", left, WS_POPUP, WS_EX_TOPMOST), 3)] {
            assert_eq!([full(&[&over, &film]), full(&[&over, &notes(0)])], [[true, false], [false, false]], "{ex}");
        }
        // it reads real windows, too (whatever is on the screen here)
        let n = windows_from(unsafe { GetTopWindow(std::ptr::null_mut()) }).map(Other::new).filter(|o| o.r.right > o.r.left).count();
        assert!(n < 5000);
    }

    /// On its way to a screen with another scale it changes its size around the mouse.
    #[test]
    fn it_stays_under_the_mouse() {
        // (held 70 of its 280 points from the left)
        let (at, left) = (1000, 930);
        let there = scaled_from(at, left, 1.5);
        assert_eq!((there, at - there), (895, 105));
        assert_eq!(scaled_from(at, there, 1.0 / 1.5), left);
        let mut l = look(&ordinary_day(), at_ten(), &Settings::default(), 1.0, 280.0);
        let (w, h) = (l.laid.w, l.laid.h);
        l.rescale(1.5);
        l.lay(280.0, 2000);
        assert!(l.laid.w == 420 && (l.laid.h as f32 / h as f32 - 1.5).abs() < 0.15, "{h} {}", l.laid.h);
        l.rescale(1.0);
        l.lay(280.0, 2000);
        assert_eq!((l.laid.w, l.laid.h), (w, h));
    }
    fn at_ten() -> DateTime<Local> {
        at(10, 0)
    }

    /// What it looks like, painted without a window.
    #[test]
    #[ignore]
    fn widget_looks() {
        let Ok(dir) = std::env::var("GCAL_UI_SHOTS") else { return };
        let _ = std::fs::create_dir_all(&dir);
        let shot = |l: &Look, name: &str| {
            let mut pic = Pic::new(l.laid.w, l.laid.h).unwrap();
            l.paint(&mut pic);
            let (w, h) = (pic.w as usize, pic.h as usize);
            std::fs::write(std::path::Path::new(&dir).join(format!("w-{name}.png")), crate::uitest::png(pic.pixels(), w, h)).unwrap();
        };
        let light = Settings { theme: ThemePref::Light, ..Default::default() };
        let dark = Settings { theme: ThemePref::Dark, alt_calendar: AltCalendar::Hebrew, ..Default::default() };
        let v = ordinary_day();
        for (name, s, scale) in [("light", &light, 1.0), ("dark", &dark, 1.0), ("light150", &light, 1.5), ("dark150", &dark, 1.5)] {
            shot(&look(&v, at(9, 27), s, scale, 280.0), &format!("day-{name}"));
            let mut l = look(&v, at(10, 52), s, scale, 280.0);
            (l.inside, l.pinned, l.hover) = (true, true, Some(Hit::Row(5)));
            shot(&l, &format!("hover-{name}"));
        }
        for (hit, name) in [(Hit::Pin, "pin"), (Hit::Close, "close"), (Hit::Day, "day"), (Hit::Join(4), "join"), (Hit::Row(0), "allday"), (Hit::Row(3), "now")] {
            let mut l = look(&v, if name == "now" { at(9, 27) } else { at(11, 10) }, &light, 1.5, 280.0);
            (l.inside, l.hover) = (true, Some(hit));
            shot(&l, &format!("on-{name}"));
        }
        // tasks that are done, and the mouse on a circle
        let mut done = v.clone();
        (done[4].done, done[6].done) = (true, true);
        done.push(item(TASKS_CAL, "Bread", at(19, 0), at(19, 30)));
        for (name, s, scale) in [("light", &light, 1.0), ("dark", &dark, 1.0), ("light150", &light, 1.5), ("dark150", &dark, 1.5)] {
            shot(&look(&done, at(17, 10), s, scale, 280.0), &format!("done-{name}"));
            for (hit, on) in [(1, "bar"), (6, "row"), (7, "todo")] {
                let mut l = look(&done, at(17, 10), s, scale, 280.0);
                (l.inside, l.hover) = (true, Some(Hit::Tick(hit)));
                shot(&l, &format!("tick-{on}-{name}"));
            }
        }
        shot(&look(&v, at(19, 0), &light, 1.5, 280.0), "evening");
        shot(&look(&[], at(9, 0), &light, 1.5, 280.0), "empty");
        shot(&look(&v[7..], at(9, 0), &dark, 1.5, 280.0), "only-tomorrow");
        shot(&look(&v, at(9, 27), &light, 1.5, 220.0), "narrow");
        shot(&look(&v, at(9, 27), &light, 1.5, 560.0), "wide");
        let mut l = look(&v, at(9, 27), &light, 1.5, 280.0);
        l.page.foot = Some(Foot { text: "Sign in again to see what's new".into(), urgent: true, event: None });
        l.lay(280.0, 2000);
        shot(&l, "signin");
        let mut l = look(&v, at(19, 0), &light, 1.5, 280.0);
        (l.inside, l.hover) = (true, Some(Hit::Foot));
        shot(&l, "on-tomorrow");
        // Hebrew everywhere
        let mut he = vec![
            item("family", "חופשה באילת", at(-24, 0), at(48, 0)),
            item(TASKS_CAL, "לשלם שכר דירה", at(0, 0), at(24, 0)),
            item("me", "הרצאה באינפי 2 עם פרופ' כהן על טורים, אינטגרלים ומה שביניהם", at(9, 0), at(10, 30)),
            item("work", "פגישה עם Sam על release 2.0", at(11, 0), at(11, 30)),
            item(TASKS_CAL, "לקנות חלב", at(18, 0), at(18, 30)),
        ];
        he[2].place = "בניין 72, חדר 114".into();
        he[3].join = Some("https://meet.google.com/abc-defg-hij".into());
        for (name, s) in [("light", &light), ("dark", &dark)] {
            shot(&look(&he, at(10, 46), s, 1.5, 280.0), &format!("hebrew-{name}"));
        }
        // birthdays
        let mut some = v.clone();
        some.extend(["Dana's birthday", "יום הולדת לסבתא"].map(|t| item(BIRTHDAYS_CAL, t, at(0, 0), at(24, 0))));
        for (name, s, scale) in [("light", &light, 1.0), ("dark", &dark, 1.0), ("light150", &light, 1.5), ("dark200", &dark, 2.0)] {
            shot(&look(&some, at(9, 27), s, scale, 280.0), &format!("birthday-{name}"));
        }
        (he[1].done, he[4].done) = (true, true);
        shot(&look(&he, at(10, 46), &light, 1.5, 280.0), "hebrew-done");
        // more than there's room for
        let many: Vec<Item> = (0..20).map(|i| item("me", &format!("Class {i}"), at(6, i * 45), at(6, i * 45 + 40))).collect();
        let mut l = look(&many, at(13, 40), &light, 1.5, 280.0);
        l.lay(280.0, 600);
        l.to_now();
        l.inside = true;
        shot(&l, "many");
        // light colors, long names, no title
        let mut odd = vec![item("family", "A very long all-day event that doesn't fit into this small bar", at(0, 0), at(24, 0)), item("me", "(No title)", at(8, 0), at(8, 5)), item("me", "Donaudampfschifffahrtselektrizitätenhauptbetriebswerkbauunterbeamtengesellschaft", at(9, 0), at(12, 0)), item("family", "Yoga 🧘 & coffee", at(14, 0), at(15, 0))];
        odd[2].place = "An address that's much longer than the widget is wide, 12345 City".into();
        shot(&look(&odd, at(9, 27), &light, 1.5, 280.0), "odd");
        // for the README
        let mut v = vec![
            item("family", "Trip to the coast", at(-24, 0), at(72, 0)),
            item(TASKS_CAL, "Pay the rent", at(0, 0), at(24, 0)),
            item("me", "Gym", at(7, 0), at(8, 0)),
            item("work", "Design review", at(10, 0), at(11, 30)),
            item("work", "1:1 with Sam", at(11, 30), at(12, 0)),
            item("me", "Lunch with Dana", at(12, 30), at(13, 30)),
            item("me", "Guitar lesson", at(18, 30), at(19, 15)),
        ];
        (v[3].place, v[5].place) = ("Room 4".into(), "Garden Café".into());
        v[4].join = Some("https://meet.google.com/abc-defg-hij".into());
        for (name, theme) in [("light", ThemePref::Light), ("dark", ThemePref::Dark)] {
            let mut l = look(&v, at(11, 18), &Settings { theme, ..Default::default() }, 2.0, 280.0);
            (l.inside, l.pinned) = (name == "light", name == "light");
            shot(&l, &format!("readme-{name}"));
        }
    }
}
