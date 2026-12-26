//! The app's own reminder popups (Settings → Notifications → Style: Calendar popup).
//!
//! Windows' notifications always appear where Windows puts them and look the way Windows
//! draws them. These popups are plain Win32 windows drawn with GDI by the background helper,
//! so they can go in any corner of any screen, in any color and size. They never take the
//! keyboard focus, stack when several are open, and pause their timeout while the mouse is
//! over them. Snooze brings the reminder back after the chosen time.

use crate::config::{self, PopupAnim, PopupPos, PopupScreen, PopupTheme, Settings, ThemePref};
use crate::notify::Content;
use chrono::{DateTime, Local};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::SHQueryUserNotificationState;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "gcal-rs-popup";
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ANIM: usize = 1;
const TIMER_LIFE: usize = 2;
/// In the snooze menu: until the event starts. (The others are minutes.)
const CMD_START: usize = 100_000;
const ANIM: Duration = Duration::from_millis(220);
const FADE_OUT: Duration = Duration::from_millis(150);
const MAX_OPEN: usize = 4;
use crate::config::SNOOZE_MINUTES as SNOOZE_CHOICES;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Btn {
    Close,
    Snooze,
    SnoozeMenu,
    Join,
    Dismiss,
}

#[derive(Clone, Copy)]
struct Look {
    bg: u32,
    fg: u32,
    dim: u32,
    btn: u32,
    btn_hover: u32,
    primary: u32,
    primary_fg: u32,
    stripe: Option<u32>,
    rounded: bool,
    anim: PopupAnim,
    timeout: u32,
    pos: PopupPos,
    snooze: u32,
}

struct Popup {
    hwnd: HWND,
    content: Content,
    /// The text under the title.
    lines: Vec<String>,
    look: Look,
    s: f32,
    w: i32,
    h: i32,
    work: RECT,
    title_rc: RECT,
    line_rcs: Vec<RECT>,
    buttons: Vec<(Btn, RECT, String)>,
    /// title, body, small, icons, button
    fonts: [HFONT; 5],
    hover: Option<Btn>,
    tracking: bool,
    inside: bool,
    shown: Instant,
    last_touch: Instant,
    move_start: Instant,
    from: (i32, i32),
    target: (i32, i32),
    closing: Option<Instant>,
    layered: bool,
    sound: bool,
}

impl Popup {
    /// "In 10 min" goes on counting. True if something else is said now.
    fn update(&mut self, now: DateTime<Local>) -> bool {
        let new = self.content.lines(now);
        // (its size stays)
        let other = new != self.lines && new.len() == self.lines.len();
        if other {
            self.lines = new;
        }
        other
    }
}

/// What's snoozed (in either style), and until when.
static SNOOZED: Mutex<Vec<(DateTime<Local>, Content)>> = Mutex::new(Vec::new());
/// How the line about that begins.
pub const SNOOZED_UNTIL: &str = "Snoozed until ";

thread_local! {
    static POPUPS: RefCell<Vec<Popup>> = const { RefCell::new(Vec::new()) };
    static ICON: Cell<HICON> = const { Cell::new(std::ptr::null_mut()) };
    static EXIT_WHEN_EMPTY: Cell<bool> = const { Cell::new(false) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn rgb(c: [u8; 3]) -> u32 {
    c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

fn luminance(c: [u8; 3]) -> f32 {
    (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) / 255.0
}

/// Windows' "app mode" (Settings → Personalization → Colors).
pub fn system_dark() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut data as *mut u32 as *mut _, &mut size)
    };
    r == 0 && data == 0
}

fn look(settings: &Settings, color: [u8; 3]) -> Look {
    let dark = match settings.theme {
        ThemePref::System => system_dark(),
        ThemePref::Light => false,
        ThemePref::Dark => true,
    };
    let filled = |bg: [u8; 3]| {
        let fg = if luminance(bg) > 0.6 { [0x1f, 0x1f, 0x1f] } else { [0xff, 0xff, 0xff] };
        (bg, fg, mix(fg, bg, 0.22), mix(bg, fg, 0.16), mix(bg, fg, 0.28), fg, bg, None)
    };
    let (bg, fg, dim, btn, hover, primary, primary_fg, stripe) = match settings.popup_theme {
        PopupTheme::EventColor => filled(color),
        PopupTheme::Custom => filled(settings.popup_color),
        t => {
            let dark = match t {
                PopupTheme::Light => false,
                PopupTheme::Dark => true,
                _ => dark,
            };
            if dark {
                ([0x2b, 0x2c, 0x30], [0xe8, 0xea, 0xed], [0x9a, 0xa0, 0xa6], [0x3c, 0x40, 0x43], [0x4a, 0x4e, 0x52], [0xa8, 0xc7, 0xfa], [0x06, 0x2e, 0x6f], Some(color))
            } else {
                ([0xff, 0xff, 0xff], [0x1f, 0x1f, 0x1f], [0x5f, 0x63, 0x68], [0xf1, 0xf3, 0xf4], [0xe3, 0xe5, 0xe8], [0x0b, 0x57, 0xd0], [0xff, 0xff, 0xff], Some(color))
            }
        }
    };
    Look {
        bg: rgb(bg),
        fg: rgb(fg),
        dim: rgb(dim),
        btn: rgb(btn),
        btn_hover: rgb(hover),
        primary: rgb(primary),
        primary_fg: rgb(primary_fg),
        stripe: stripe.map(rgb),
        rounded: settings.popup_rounded,
        anim: settings.popup_anim,
        timeout: settings.popup_timeout,
        pos: settings.popup_pos,
        snooze: settings.snooze_minutes.max(1),
    }
}

fn snooze_label(m: u32) -> String {
    match m {
        m if m >= 60 => crate::config::snooze_name(m),
        m => format!("{m} min"),
    }
}

/// True while a full-screen app, game or presentation is running (Windows holds its own
/// notifications back then too).
pub fn fullscreen_busy() -> bool {
    let mut state = 0;
    let ok = unsafe { SHQueryUserNotificationState(&mut state) } == 0;
    // QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE, QUNS_APP
    ok && matches!(state, 2 | 3 | 4 | 7)
}

/// For `--test-notification`: quit the message loop when the last popup closes.
pub fn exit_when_empty() {
    EXIT_WHEN_EMPTY.with(|c| c.set(true));
}

pub fn open_count() -> usize {
    POPUPS.with(|p| p.borrow().len())
}

/// What's on the screen.
pub fn open() -> Vec<Content> {
    let all = |p: &Vec<Popup>| p.iter().filter(|p| p.closing.is_none()).map(|p| p.content.clone()).collect();
    POPUPS.with(|p| p.try_borrow().map(|p| all(&p)).unwrap_or_default())
}

/// Snoozed reminders whose time has come.
pub fn take_snoozed(now: DateTime<Local>) -> Vec<Content> {
    let mut s = SNOOZED.lock().unwrap();
    let (due, wait): (Vec<_>, Vec<_>) = s.drain(..).partition(|(t, _)| *t <= now);
    *s = wait;
    if !due.is_empty() {
        save_snoozed(&s);
    }
    due.into_iter().map(|(_, c)| c).collect()
}

pub fn snoozed_path() -> std::path::PathBuf {
    config::data_dir().join("snoozed.json")
}

/// Keeps what's snoozed for when the PC (or just the helper) starts again.
fn save_snoozed(v: &[(DateTime<Local>, Content)]) {
    if EXIT_WHEN_EMPTY.with(|c| c.get()) {
        return; // (only a test)
    }
    if let Ok(s) = serde_json::to_string(v) {
        config::write_atomic(&snoozed_path(), s);
    }
}

/// The ones that were snoozed when the helper ended, unless that's long ago.
pub fn load_snoozed() {
    let mut v: Vec<(DateTime<Local>, Content)> = config::read_json(&snoozed_path()).ok().flatten().unwrap_or_default();
    v.retain(|(t, _)| Local::now() - *t < chrono::Duration::hours(12));
    *SNOOZED.lock().unwrap() = v;
}

/// This reminder comes back then.
pub fn snooze_until(mut c: Content, back: DateTime<Local>) {
    let h24 = Settings::load().use_24h;
    let text: Vec<&str> = c.body.lines().filter(|l| !l.starts_with(SNOOZED_UNTIL)).take(2).collect();
    c.body = format!("{}\n{SNOOZED_UNTIL}{}", text.join("\n"), crate::model::fmt_time(&back, h24));
    let mut s = SNOOZED.lock().unwrap();
    s.push((back, c));
    save_snoozed(&s);
}

pub(crate) fn is_rtl(s: &str) -> bool {
    for ch in s.chars() {
        let c = ch as u32;
        if (0x0590..=0x08ff).contains(&c) || (0xfb1d..=0xfdff).contains(&c) || (0xfe70..=0xfeff).contains(&c) {
            return true;
        }
        if ch.is_alphabetic() {
            return false;
        }
    }
    false
}

pub(crate) fn font(px: f32, weight: i32, face: &str) -> HFONT {
    let f = wide(face);
    unsafe { CreateFontW(-(px.round() as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as _, OUT_DEFAULT_PRECIS as _, CLIP_DEFAULT_PRECIS as _, CLEARTYPE_QUALITY as _, 0, f.as_ptr()) }
}

fn work_area(screen: PopupScreen) -> (RECT, f32) {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if screen == PopupScreen::Mouse {
            GetCursorPos(&mut pt);
        }
        let mon = MonitorFromPoint(pt, if screen == PopupScreen::Mouse { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTOPRIMARY });
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (mi.rcWork, dx as f32 / 96.0)
    }
}

fn text_width(hdc: HDC, f: HFONT, s: &str) -> i32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE { cx: 0, cy: 0 };
    unsafe {
        SelectObject(hdc, f);
        GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32, &mut sz);
    }
    sz.cx
}

pub(crate) fn line_height(hdc: HDC, f: HFONT) -> i32 {
    let mut tm: TEXTMETRICW = unsafe { std::mem::zeroed() };
    unsafe {
        SelectObject(hdc, f);
        GetTextMetricsW(hdc, &mut tm);
    }
    tm.tmHeight
}

/// Lays the popup out: sizes, text rectangles and buttons.
fn layout(p: &mut Popup) {
    let s = p.s;
    let px = |v: f32| (v * s).round() as i32;
    let w = px(360.0);
    let pad = px(16.0);
    let left = pad + if p.look.stripe.is_some() { px(6.0) } else { 0 };
    let inner = w - left - pad;
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        // close button in the header
        let mut buttons = vec![(Btn::Close, RECT { left: w - pad - px(22.0), top: pad - px(5.0), right: w - pad + px(4.0), bottom: pad + px(21.0) }, "\u{E8BB}".to_string())];
        let mut y = pad + px(26.0);
        // title: up to two lines
        let th1 = line_height(hdc, p.fonts[0]);
        let mut rc = RECT { left, top: y, right: left + inner, bottom: y };
        let t = wide(&p.content.title);
        SelectObject(hdc, p.fonts[0]);
        DrawTextW(hdc, t.as_ptr(), -1, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
        let th = (rc.bottom - rc.top).clamp(th1, th1 * 2);
        p.title_rc = RECT { left, top: y, right: left + inner, bottom: y + th };
        y += th + px(4.0);
        let lh = line_height(hdc, p.fonts[1]);
        p.line_rcs.clear();
        for _ in p.lines.iter().take(3) {
            p.line_rcs.push(RECT { left, top: y, right: left + inner, bottom: y + lh });
            y += lh + px(2.0);
        }
        y += px(12.0);
        let bh = px(32.0);
        let mut x = left;
        let bw = |label: &str, extra: f32| text_width(hdc, p.fonts[4], label) + px(extra);
        if p.content.reminder {
            let label = format!("Snooze {}", snooze_label(p.look.snooze));
            let wd = bw(&label, 26.0);
            buttons.push((Btn::Snooze, RECT { left: x, top: y, right: x + wd, bottom: y + bh }, label));
            x += wd + px(2.0);
            buttons.push((Btn::SnoozeMenu, RECT { left: x, top: y, right: x + px(30.0), bottom: y + bh }, "\u{E70D}".into()));
            x += px(30.0) + px(8.0);
        }
        if p.content.join.is_some() {
            let wd = bw("Join", 32.0);
            buttons.push((Btn::Join, RECT { left: x, top: y, right: x + wd, bottom: y + bh }, "Join".into()));
        }
        let wd = bw("Dismiss", 28.0);
        buttons.push((Btn::Dismiss, RECT { left: w - pad - wd, top: y, right: w - pad, bottom: y + bh }, "Dismiss".into()));
        ReleaseDC(std::ptr::null_mut(), hdc);
        p.buttons = buttons;
        p.w = w;
        p.h = y + bh + pad;
    }
}

fn fill(hdc: HDC, rc: &RECT, c: u32) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(hdc, rc, b);
        DeleteObject(b);
    }
}

fn round_rect(hdc: HDC, rc: &RECT, c: u32, r: i32) {
    unsafe {
        let b = CreateSolidBrush(c);
        let pen = CreatePen(PS_SOLID, 1, c);
        let ob = SelectObject(hdc, b);
        let op = SelectObject(hdc, pen);
        RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, r, r);
        SelectObject(hdc, ob);
        SelectObject(hdc, op);
        DeleteObject(b);
        DeleteObject(pen);
    }
}

fn text(hdc: HDC, f: HFONT, color: u32, s: &str, rc: &RECT, flags: u32) {
    let w = wide(s);
    let mut r = *rc;
    let rtl = if is_rtl(s) { DT_RTLREADING | DT_RIGHT } else { 0 };
    let flags = if flags & DT_CENTER != 0 { flags } else { flags | rtl };
    unsafe {
        SelectObject(hdc, f);
        SetTextColor(hdc, color);
        DrawTextW(hdc, w.as_ptr(), -1, &mut r, flags | DT_NOPREFIX);
    }
}

fn paint(p: &Popup, hdc: HDC) {
    let s = p.s;
    let px = |v: f32| (v * s).round() as i32;
    let l = &p.look;
    let all = RECT { left: 0, top: 0, right: p.w, bottom: p.h };
    fill(hdc, &all, l.bg);
    if let Some(c) = l.stripe {
        fill(hdc, &RECT { left: 0, top: 0, right: px(6.0), bottom: p.h }, c);
    }
    unsafe { SetBkMode(hdc, TRANSPARENT as _) };
    let pad = px(16.0);
    let left = pad + if l.stripe.is_some() { px(6.0) } else { 0 };
    // header: icon + "Calendar"
    let ic = ICON.with(|i| i.get());
    let isz = px(16.0);
    if !ic.is_null() {
        unsafe { DrawIconEx(hdc, left, pad, ic, isz, isz, 0, std::ptr::null_mut(), DI_NORMAL) };
    }
    let hdr = RECT { left: left + isz + px(8.0), top: pad - px(1.0), right: p.w - pad - px(30.0), bottom: pad + isz + px(1.0) };
    text(hdc, p.fonts[2], l.dim, "Calendar", &hdr, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
    text(hdc, p.fonts[0], l.fg, &p.content.title, &p.title_rc, DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS);
    for (line, rc) in p.lines.iter().zip(&p.line_rcs) {
        text(hdc, p.fonts[1], l.dim, line, rc, DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    for (b, rc, label) in &p.buttons {
        let hover = p.hover == Some(*b);
        let (bg, fg, f) = match b {
            Btn::Close => (if hover { Some(l.btn_hover) } else { None }, l.dim, p.fonts[3]),
            Btn::Join => (Some(l.primary), l.primary_fg, p.fonts[4]),
            Btn::SnoozeMenu => (Some(if hover { l.btn_hover } else { l.btn }), l.fg, p.fonts[3]),
            _ => (Some(if hover { l.btn_hover } else { l.btn }), l.fg, p.fonts[4]),
        };
        if let Some(bg) = bg {
            round_rect(hdc, rc, bg, if *b == Btn::Close { px(26.0) } else { px(16.0) });
        }
        text(hdc, f, fg, label, rc, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        if *b == Btn::Join && hover {
            // hover cue: a thin ring in the text color
            unsafe {
                let pen = CreatePen(PS_SOLID, px(1.5).max(1), l.primary_fg);
                let op = SelectObject(hdc, pen);
                let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                RoundRect(hdc, rc.left + 2, rc.top + 2, rc.right - 2, rc.bottom - 2, px(14.0), px(14.0));
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                DeleteObject(pen);
            }
        }
    }
}

fn register_class() {
    if REGISTERED.with(|r| r.replace(true)) {
        return;
    }
    unsafe {
        let class = wide(CLASS);
        let wc = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(std::ptr::null()),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    }
    ICON.with(|i| i.set(crate::notify::make_icon(64)));
}

/// Shows a popup. `sound`: play the reminder sound from the settings.
pub fn show(content: Content, settings: &Settings, sound: bool) {
    register_class();
    // an older one about the same event closes, and when there are too many, the oldest ones
    let old: Vec<HWND> = POPUPS.with(|p| {
        let p = p.borrow();
        let same = |x: &&Popup| !content.about.is_empty() && x.content.about == content.about;
        let (same, others): (Vec<&Popup>, Vec<&Popup>) = p.iter().filter(|x| x.closing.is_none()).partition(same);
        let n = (others.len() + 1).saturating_sub(MAX_OPEN);
        same.iter().chain(&others[..n]).map(|x| x.hwnd).collect()
    });
    for h in old {
        close(h);
    }
    let (work, dpi) = work_area(settings.popup_screen);
    let s = dpi * settings.popup_size.scale();
    let look = look(settings, content.color);
    let fonts = [
        font(15.0 * s, 600, "Segoe UI"),
        font(13.0 * s, 400, "Segoe UI"),
        font(12.0 * s, 400, "Segoe UI"),
        font(10.0 * s, 400, "Segoe MDL2 Assets"),
        font(13.0 * s, 600, "Segoe UI"),
    ];
    let now = Instant::now();
    let mut p = Popup {
        hwnd: std::ptr::null_mut(),
        lines: content.lines(Local::now()),
        content,
        look,
        s,
        w: 0,
        h: 0,
        work,
        title_rc: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        line_rcs: vec![],
        buttons: vec![],
        fonts,
        hover: None,
        tracking: false,
        inside: false,
        shown: now,
        last_touch: now,
        move_start: now,
        from: (0, 0),
        target: (0, 0),
        closing: None,
        layered: look.anim != PopupAnim::None,
        sound: false,
    };
    layout(&mut p);
    let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | if p.layered { WS_EX_LAYERED } else { 0 };
    let class = wide(CLASS);
    let title = wide("Calendar reminder");
    let hwnd = unsafe {
        CreateWindowExW(ex, class.as_ptr(), title.as_ptr(), WS_POPUP, -32000, -32000, p.w, p.h, std::ptr::null_mut(), std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null())
    };
    if hwnd.is_null() {
        for f in p.fonts {
            unsafe { DeleteObject(f) };
        }
        return;
    }
    p.hwnd = hwnd;
    unsafe {
        // Windows 11 rounded (2) or square (1) corners
        let pref: u32 = if look.rounded { 2 } else { 1 };
        DwmSetWindowAttribute(hwnd, 33, &pref as *const u32 as *const _, 4);
        if p.layered {
            SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        }
    }
    if sound {
        crate::sound::play(settings, settings.notify_repeat && p.content.reminder);
        p.sound = true;
    }
    POPUPS.with(|v| v.borrow_mut().push(p));
    restack(Some(hwnd));
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_LIFE, if look.timeout > 0 { 250 } else { 1000 }, None);
    }
}

/// Recomputes where each popup belongs (oldest nearest the corner) and starts moving them.
/// `new`: a just-created popup, which slides in from the edge instead.
fn restack(new: Option<HWND>) {
    let moves: Vec<(HWND, i32, i32)> = POPUPS.with(|v| {
        let mut v = v.borrow_mut();
        let mut offsets: Vec<(PopupPos, RECT, i32)> = vec![];
        let mut out = vec![];
        for p in v.iter_mut().filter(|p| p.closing.is_none()) {
            let m = (12.0 * p.s).round() as i32;
            let gap = (10.0 * p.s).round() as i32;
            let key = |o: &(PopupPos, RECT, i32)| o.0 == p.look.pos && o.1.left == p.work.left && o.1.top == p.work.top;
            let off = offsets.iter().find(|o| key(o)).map_or(0, |o| o.2);
            match offsets.iter_mut().find(|o| key(o)) {
                Some(o) => o.2 += p.h + gap,
                None => offsets.push((p.look.pos, p.work, p.h + gap)),
            }
            let wr = p.work;
            use PopupPos::*;
            let x = match p.look.pos {
                BottomRight | TopRight => wr.right - p.w - m,
                BottomLeft | TopLeft => wr.left + m,
                TopCenter | BottomCenter | Center => (wr.left + wr.right - p.w) / 2,
            };
            let y = match p.look.pos {
                BottomRight | BottomLeft | BottomCenter => wr.bottom - m - p.h - off,
                TopRight | TopLeft | TopCenter => wr.top + m + off,
                Center => (wr.top + wr.bottom - p.h) / 2 + off,
            };
            let is_new = Some(p.hwnd) == new;
            if is_new {
                let d = if p.look.anim == PopupAnim::Slide { (48.0 * p.s) as i32 } else { 0 };
                let (dx, dy) = match p.look.pos {
                    BottomRight | TopRight => (d, 0),
                    BottomLeft | TopLeft => (-d, 0),
                    TopCenter => (0, -d),
                    BottomCenter | Center => (0, d),
                };
                p.from = (x + dx, y + dy);
            } else if p.target != (x, y) {
                p.from = current_pos(p);
            } else {
                continue;
            }
            p.target = (x, y);
            p.move_start = Instant::now();
            out.push((p.hwnd, p.from.0, p.from.1));
        }
        out
    });
    for (h, x, y) in moves {
        unsafe {
            SetWindowPos(h, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            SetTimer(h, TIMER_ANIM, 15, None);
        }
    }
}

fn current_pos(p: &Popup) -> (i32, i32) {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(p.hwnd, &mut rc) };
    (rc.left, rc.top)
}

fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Starts closing a popup (fades out first when animations are on).
fn close(hwnd: HWND) {
    let fade = POPUPS.with(|v| {
        let mut v = v.borrow_mut();
        let Some(p) = v.iter_mut().find(|p| p.hwnd == hwnd) else { return None };
        if p.closing.is_some() {
            return Some(true);
        }
        p.closing = Some(Instant::now());
        Some(p.layered)
    });
    match fade {
        Some(true) => unsafe {
            SetTimer(hwnd, TIMER_ANIM, 15, None);
        },
        Some(false) => unsafe {
            DestroyWindow(hwnd);
        },
        None => {}
    }
    restack(None);
}

fn snooze(hwnd: HWND, back: DateTime<Local>) {
    if let Some(c) = with(hwnd, |p| p.content.clone()) {
        snooze_until(c, back);
    }
    close(hwnd);
}

fn in_minutes(m: u32) -> DateTime<Local> {
    Local::now() + chrono::Duration::minutes(m as i64)
}

fn hit(p: &Popup, x: i32, y: i32) -> Option<Btn> {
    p.buttons.iter().find(|(_, r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|b| b.0)
}

fn with<R>(hwnd: HWND, f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    POPUPS.with(|v| v.borrow_mut().iter_mut().find(|p| p.hwnd == hwnd).map(f))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                POPUPS.with(|v| {
                    if let Some(p) = v.borrow().iter().find(|p| p.hwnd == hwnd) {
                        let mem = CreateCompatibleDC(hdc);
                        let bmp = CreateCompatibleBitmap(hdc, p.w, p.h);
                        let old = SelectObject(mem, bmp);
                        paint(p, mem);
                        BitBlt(hdc, 0, 0, p.w, p.h, mem, 0, 0, SRCCOPY);
                        SelectObject(mem, old);
                        DeleteObject(bmp);
                        DeleteDC(mem);
                    }
                });
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_SETCURSOR => {
                if with(hwnd, |p| p.inside).unwrap_or(false) {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
                    return 1;
                }
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
                let (changed, track) = with(hwnd, |p| {
                    let h = hit(p, x, y);
                    let changed = h != p.hover;
                    p.hover = h;
                    p.inside = true;
                    p.last_touch = Instant::now();
                    let track = !p.tracking;
                    p.tracking = true;
                    (changed, track)
                })
                .unwrap_or((false, false));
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
                with(hwnd, |p| {
                    p.tracking = false;
                    p.inside = false;
                    p.hover = None;
                    p.last_touch = Instant::now();
                });
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            WM_RBUTTONUP => {
                close(hwnd);
                return 0;
            }
            WM_LBUTTONUP => {
                let (x, y) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
                let Some((b, join, snooze_m, menu_at)) = with(hwnd, |p| {
                    let b = hit(p, x, y);
                    let at = p.buttons.iter().find(|x| x.0 == Btn::Snooze).map(|x| (x.1.left, x.1.bottom));
                    (b, p.content.join.clone(), p.look.snooze, at)
                }) else {
                    return 0;
                };
                match b {
                    Some(Btn::Close) | Some(Btn::Dismiss) => close(hwnd),
                    Some(Btn::Snooze) => snooze(hwnd, in_minutes(snooze_m)),
                    Some(Btn::SnoozeMenu) => {
                        let menu = CreatePopupMenu();
                        let start = with(hwnd, |p| p.content.starts_later(Local::now())).flatten();
                        if start.is_some() {
                            AppendMenuW(menu, MF_STRING, CMD_START, wide("Snooze until it starts").as_ptr());
                            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                        }
                        for m in SNOOZE_CHOICES {
                            let w = wide(&format!("Snooze {}", snooze_label(m)));
                            AppendMenuW(menu, MF_STRING, m as usize, w.as_ptr());
                        }
                        let (mx, my) = menu_at.unwrap_or((x, y));
                        let mut pt = POINT { x: mx, y: my };
                        ClientToScreen(hwnd, &mut pt);
                        // the menu needs the foreground to close when clicking elsewhere
                        SetForegroundWindow(hwnd);
                        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0, hwnd, std::ptr::null());
                        DestroyMenu(menu);
                        match start.filter(|_| cmd as usize == CMD_START) {
                            Some(t) => snooze(hwnd, t),
                            None if cmd > 0 => snooze(hwnd, in_minutes(cmd as u32)),
                            None => {}
                        }
                    }
                    Some(Btn::Join) => {
                        if let Some(j) = join {
                            let _ = crate::model::open_web(&j);
                        }
                        close(hwnd);
                    }
                    None => {
                        crate::notify::open_app(with(hwnd, |p| p.content.wanted()).flatten().as_ref());
                        close(hwnd);
                    }
                }
                return 0;
            }
            WM_TIMER => {
                if wp == TIMER_LIFE {
                    let expire = with(hwnd, |p| p.closing.is_none() && p.look.timeout > 0 && !p.inside && p.last_touch.elapsed() >= Duration::from_secs(p.look.timeout as u64)).unwrap_or(false);
                    if expire {
                        close(hwnd);
                    } else if with(hwnd, |p| p.update(Local::now())).unwrap_or(false) {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                } else if wp == TIMER_ANIM {
                    enum Step {
                        Move(i32, i32, u8, bool),
                        Destroy,
                    }
                    let step = with(hwnd, |p| {
                        if let Some(c) = p.closing {
                            let t = c.elapsed().as_secs_f32() / FADE_OUT.as_secs_f32();
                            if t >= 1.0 {
                                return Step::Destroy;
                            }
                            let (x, y) = current_pos(p);
                            return Step::Move(x, y, (255.0 * (1.0 - t)) as u8, false);
                        }
                        let t = (p.move_start.elapsed().as_secs_f32() / ANIM.as_secs_f32()).min(1.0);
                        let e = ease(t);
                        let x = p.from.0 + ((p.target.0 - p.from.0) as f32 * e).round() as i32;
                        let y = p.from.1 + ((p.target.1 - p.from.1) as f32 * e).round() as i32;
                        let a = (p.shown.elapsed().as_secs_f32() / ANIM.as_secs_f32()).min(1.0);
                        Step::Move(x, y, (255.0 * a) as u8, t >= 1.0 && a >= 1.0)
                    });
                    match step {
                        Some(Step::Destroy) => {
                            DestroyWindow(hwnd);
                        }
                        Some(Step::Move(x, y, a, done)) => {
                            SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                            if with(hwnd, |p| p.layered).unwrap_or(false) {
                                SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                            }
                            if done {
                                KillTimer(hwnd, TIMER_ANIM);
                            }
                        }
                        None => {}
                    }
                }
                return 0;
            }
            WM_DESTROY => {
                let removed = POPUPS.with(|v| {
                    let mut v = v.borrow_mut();
                    let i = v.iter().position(|p| p.hwnd == hwnd)?;
                    Some(v.remove(i))
                });
                if let Some(p) = removed {
                    for f in p.fonts {
                        DeleteObject(f);
                    }
                    let sounding = POPUPS.with(|v| v.borrow().iter().any(|x| x.sound && x.closing.is_none()));
                    if p.sound && !sounding {
                        crate::sound::stop();
                    }
                }
                restack(None);
                if open_count() == 0 && EXIT_WHEN_EMPTY.with(|c| c.get()) {
                    PostQuitMessage(0);
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Runs a message loop until every popup is closed (for `--test-notification`).
pub fn run_until_closed() {
    exit_when_empty();
    if open_count() == 0 {
        return;
    }
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Makes the helper process DPI-aware so popups are sharp on scaled screens.
pub fn dpi_aware() {
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
