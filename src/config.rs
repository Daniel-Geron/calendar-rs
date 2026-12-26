//! Paths, OAuth client credentials, user settings and the on-disk event cache.

use crate::model::{Calendar, Event, Ym};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn data_dir() -> PathBuf {
    #[cfg(not(test))]
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    #[cfg(test)]
    let base = test_dir();
    let dir = base.join("gcal-rs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Tests never read or write the real settings: each has a folder of its own, deleted when it ends.
/// (What it does in the background uses the same one.)
#[cfg(test)]
fn test_dir() -> PathBuf {
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    thread_local! {
        static DIR: Dir = Dir(std::env::temp_dir().join(format!("gcal-rs-test-{}-{:?}", std::process::id(), std::thread::current().id())));
    }
    FOLDER.with_borrow(|d| d.clone()).unwrap_or_else(|| DIR.with(|d| d.0.clone()))
}

#[cfg(test)]
thread_local! {
    /// The folder of the test this thread works for.
    static FOLDER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Runs something in the background.
pub fn in_background(f: impl FnOnce() + Send + 'static) {
    #[cfg(test)]
    let dir = test_dir();
    std::thread::spawn(move || {
        #[cfg(test)]
        FOLDER.set(Some(dir));
        f()
    });
}

/// `gcal --demo`: made-up calendars, nothing saved. Tests always run like this.
pub fn demo() -> bool {
    cfg!(test) || std::env::args().any(|a| a == "--demo")
}

/// Writes a file so readers never see it half-written (the background helper reads these files
/// while the app saves them): write a temp file, then rename it over the old one.
pub fn write_atomic(path: &Path, data: impl AsRef<[u8]>) {
    if demo() && !cfg!(test) {
        return;
    }
    // (each process has its own, or one could rename what the other is still writing)
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&tmp, data).is_ok() {
        // (someone may just be reading the old one)
        for _ in 0..10 {
            if std::fs::rename(&tmp, path).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = std::fs::remove_file(&tmp);
}

/// Reads a file. None if there isn't one; an error if it's there but can't be read right now.
fn read_text(path: &Path) -> std::io::Result<Option<String>> {
    let mut tries = 0;
    loop {
        match std::fs::read_to_string(path) {
            Ok(s) => return Ok(Some(s.trim_start_matches('\u{feff}').to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if tries >= 10 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Keeps a copy of a file nobody can make sense of (cut off by a full disk, say): the next save
/// writes over it.
fn keep_bad(path: &Path) {
    let _ = std::fs::copy(path, path.with_extension("bad.json"));
}

/// Reads one of this app's files. An error means there is one, but it can't be read right now: it
/// must not be written over then.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> std::io::Result<Option<T>> {
    let Some(text) = read_text(path)? else { return Ok(None) };
    let v = serde_json::from_str(&text).ok();
    if v.is_none() {
        keep_bad(path);
    }
    Ok(v)
}

/// Reads settings. One that can't be read (from a newer version, say) is the way it is by
/// default, and all the others stay.
pub fn read_settings<T: Default + Serialize + DeserializeOwned>(path: &Path) -> T {
    let Ok(Some(text)) = read_text(path) else { return T::default() };
    if let Ok(v) = serde_json::from_str(&text) {
        return v;
    }
    keep_bad(path);
    let Ok(file) = serde_json::from_str::<Map<String, Value>>(&text) else { return T::default() };
    let Ok(Value::Object(mut all)) = serde_json::to_value(T::default()) else { return T::default() };
    for (k, v) in file {
        let was = all.insert(k.clone(), v);
        if serde_json::from_value::<T>(Value::Object(all.clone())).is_err() {
            match was {
                Some(w) => all.insert(k, w),
                None => all.remove(&k),
            };
        }
    }
    serde_json::from_value(Value::Object(all)).unwrap_or_default()
}

/// Only one at a time: the app and its background helper both change some files.
pub struct Turn(windows_sys::Win32::Foundation::HANDLE);

impl Turn {
    pub fn wait(what: &str) -> Turn {
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        let name: Vec<u16> = format!("Local\\gcal-rs-{what}").encode_utf16().chain(Some(0)).collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if !h.is_null() {
                WaitForSingleObject(h, 5000);
            }
            Turn(h)
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone)]
pub struct ClientCreds {
    pub id: String,
    pub secret: String,
}

/// Looks for OAuth client credentials, in order:
/// 1. `GCAL_CLIENT_ID` / `GCAL_CLIENT_SECRET` environment variables
/// 2. any `client_secret*.json` (as downloaded from Google Cloud Console) in `%APPDATA%\gcal-rs`
/// 3. the same variables baked in at compile time
pub fn load_client() -> Option<ClientCreds> {
    if let (Ok(id), Ok(secret)) = (
        std::env::var("GCAL_CLIENT_ID"),
        std::env::var("GCAL_CLIENT_SECRET"),
    ) {
        if !id.is_empty() {
            return Some(ClientCreds { id, secret });
        }
    }
    if let Ok(rd) = std::fs::read_dir(data_dir()) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("client_secret") && name.ends_with(".json") {
                if let Some(c) = std::fs::read_to_string(entry.path())
                    .ok()
                    .and_then(|s| parse_client(&s))
                {
                    return Some(c);
                }
            }
        }
    }
    match (option_env!("GCAL_CLIENT_ID"), option_env!("GCAL_CLIENT_SECRET")) {
        (Some(id), Some(secret)) if !id.is_empty() => Some(ClientCreds {
            id: id.into(),
            secret: secret.into(),
        }),
        _ => None,
    }
}

fn parse_client(s: &str) -> Option<ClientCreds> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let o = v.get("installed").or_else(|| v.get("web")).unwrap_or(&v);
    Some(ClientCreds {
        id: o.get("client_id")?.as_str()?.to_string(),
        secret: o
            .get("client_secret")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum View {
    Day,
    Week,
    Month,
    Schedule,
    FourDays,
    Year,
}

pub const ALL_VIEWS: [View; 6] = [View::Day, View::Week, View::Month, View::Year, View::Schedule, View::FourDays];

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Day => "Day",
            View::Week => "Week",
            View::Month => "Month",
            View::Schedule => "Schedule",
            View::FourDays => "4 days",
            View::Year => "Year",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            View::Day => "D",
            View::Week => "W",
            View::Month => "M",
            View::Schedule => "A",
            View::FourDays => "X",
            View::Year => "Y",
        }
    }
}

/// Dates from another calendar shown next to the usual ones (Google's "Alternate calendar").
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum AltCalendar {
    Off,
    /// In Hebrew letters: כ״ד כסלו
    Hebrew,
    /// With English month names: 24 Kislev
    HebrewLatin,
}

impl AltCalendar {
    pub fn label(self) -> &'static str {
        match self {
            AltCalendar::Off => "None",
            AltCalendar::Hebrew => "Hebrew, in Hebrew letters",
            AltCalendar::HebrewLatin => "Hebrew, English month names",
        }
    }
}

/// The custom view's lengths: 2 to 7 days, or 2 to 4 weeks (Google's "Set custom view").
pub const CUSTOM_LENGTHS: [u32; 9] = [2, 3, 4, 5, 6, 7, 14, 21, 28];

pub fn custom_label(days: u32) -> String {
    if days >= 14 { format!("{} weeks", days / 7) } else { format!("{days} days") }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum ThemePref {
    System,
    Light,
    Dark,
}

/// Snooze lengths offered everywhere (minutes).
pub const SNOOZE_MINUTES: [u32; 9] = [1, 2, 3, 5, 10, 15, 30, 60, 120];

pub fn snooze_name(m: u32) -> String {
    match m {
        1 => "1 minute".into(),
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

/// How reminders are shown.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum NotifyStyle {
    /// Windows' own notifications (Action Center). Windows decides where and how they look.
    Windows,
    /// The app's own popup window, which can be placed and colored.
    Popup,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum PopupPos {
    BottomRight,
    TopRight,
    BottomLeft,
    TopLeft,
    TopCenter,
    BottomCenter,
    Center,
}

impl PopupPos {
    pub const ALL: [(PopupPos, &'static str); 7] = [
        (PopupPos::BottomRight, "Bottom right"),
        (PopupPos::TopRight, "Top right"),
        (PopupPos::BottomLeft, "Bottom left"),
        (PopupPos::TopLeft, "Top left"),
        (PopupPos::TopCenter, "Top center"),
        (PopupPos::BottomCenter, "Bottom center"),
        (PopupPos::Center, "Middle of the screen"),
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum PopupScreen {
    Main,
    /// The monitor the mouse is on when the reminder fires.
    Mouse,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum PopupTheme {
    /// Follows the app's theme setting.
    App,
    Light,
    Dark,
    /// Filled with the event's color.
    EventColor,
    /// Filled with `popup_color`.
    Custom,
}

impl PopupTheme {
    pub const ALL: [(PopupTheme, &'static str); 5] = [
        (PopupTheme::App, "Same as the app"),
        (PopupTheme::Light, "Light"),
        (PopupTheme::Dark, "Dark"),
        (PopupTheme::EventColor, "Event's color"),
        (PopupTheme::Custom, "Custom color"),
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum PopupSize {
    Small,
    Normal,
    Large,
}

impl PopupSize {
    pub const ALL: [(PopupSize, &'static str); 3] = [(PopupSize::Small, "Small"), (PopupSize::Normal, "Normal"), (PopupSize::Large, "Large")];
    pub fn scale(self) -> f32 {
        match self {
            PopupSize::Small => 0.85,
            PopupSize::Normal => 1.0,
            PopupSize::Large => 1.3,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum PopupAnim {
    Slide,
    Fade,
    None,
}

impl PopupAnim {
    pub const ALL: [(PopupAnim, &'static str); 3] = [(PopupAnim::Slide, "Slide in"), (PopupAnim::Fade, "Fade in"), (PopupAnim::None, "Just appear")];
}

/// Reminder sound.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum NotifySound {
    /// Windows' notification sound (follows Windows' sound and Do Not Disturb settings).
    Windows,
    Calendar,
    Chimes,
    Ding,
    Chord,
    Tada,
    Message,
    Alarm,
    Ring,
    /// `notify_sound_file`
    Custom,
}

impl NotifySound {
    pub const ALL: [(NotifySound, &'static str); 10] = [
        (NotifySound::Windows, "Windows default"),
        (NotifySound::Calendar, "Calendar"),
        (NotifySound::Chimes, "Chimes"),
        (NotifySound::Ding, "Ding"),
        (NotifySound::Chord, "Chord"),
        (NotifySound::Tada, "Tada"),
        (NotifySound::Message, "Message"),
        (NotifySound::Alarm, "Alarm"),
        (NotifySound::Ring, "Ringing phone"),
        (NotifySound::Custom, "My own sound file…"),
    ];
    /// The file in `C:\Windows\Media` this sound plays (None: Windows' toast sound / custom file).
    pub fn media_file(self) -> Option<&'static str> {
        Some(match self {
            NotifySound::Windows | NotifySound::Calendar => "Windows Notify Calendar.wav",
            NotifySound::Chimes => "chimes.wav",
            NotifySound::Ding => "Windows Ding.wav",
            NotifySound::Chord => "chord.wav",
            NotifySound::Tada => "tada.wav",
            NotifySound::Message => "Windows Notify Messaging.wav",
            NotifySound::Alarm => "Alarm01.wav",
            NotifySound::Ring => "Ring01.wav",
            NotifySound::Custom => return None,
        })
    }
}

/// A named event color ("Work", "Gym"...), like Google Calendar's event labels.
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct Label {
    pub name: String,
    /// Google event colorId ("1".."11")
    pub color: String,
}

fn default_labels() -> Vec<Label> {
    [("Gym/Exercise", "4"), ("Work", "11"), ("Finance", "5"), ("Health", "2"), ("Game", "1"), ("Study", "3"), ("Chores", "8")]
        .iter()
        .map(|(n, c)| Label { name: n.to_string(), color: c.to_string() })
        .collect()
}

/// Where the window was when it was closed (screen pixels, its size when not maximized).
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
pub struct WindowPlace {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub window: Option<WindowPlace>,
    pub view: View,
    pub week_starts_monday: bool,
    pub use_24h: bool,
    pub show_weekends: bool,
    pub theme: ThemePref,
    pub sidebar: bool,
    pub hour_height: f32,
    pub show_declined: bool,
    pub week_numbers: bool,
    /// minutes
    pub default_duration: u32,
    /// Background reminders (works when the app is closed).
    pub notifications: bool,
    /// Every event also notifies when it starts, and when it ends (on this PC).
    pub notify_every_start: bool,
    pub notify_every_end: bool,
    pub notify_sound: bool,
    /// Default snooze length offered in notifications (minutes).
    pub snooze_minutes: u32,
    pub labels: Vec<Label>,
    /// Show Google Tasks in the calendar.
    pub show_tasks: bool,
    /// Task list new tasks go to.
    pub default_task_list: Option<String>,
    /// The color of tasks, if it isn't the usual one.
    pub tasks_color: Option<[u8; 3]>,
    /// ...and that of birthdays.
    pub birthdays_color: Option<[u8; 3]>,
    /// Per-calendar visibility toggled by the user. Missing => use Google's `selected` flag.
    pub cal_visible: HashMap<String, bool>,
    // ---- notification look and sound
    pub notify_style: NotifyStyle,
    pub popup_pos: PopupPos,
    pub popup_screen: PopupScreen,
    pub popup_theme: PopupTheme,
    pub popup_color: [u8; 3],
    pub popup_size: PopupSize,
    pub popup_rounded: bool,
    pub popup_anim: PopupAnim,
    /// Seconds before a popup goes away by itself; 0 = stays until dismissed.
    pub popup_timeout: u32,
    /// Hold popups back while a full-screen app, game or presentation is running.
    pub popup_wait_fullscreen: bool,
    pub notify_sound_kind: NotifySound,
    pub notify_sound_file: String,
    /// 0..=100
    pub notify_volume: u32,
    /// Repeat the sound until the reminder is snoozed or dismissed (popup style).
    pub notify_repeat: bool,
    // ---- like Google Calendar's settings
    pub alt_calendar: AltCalendar,
    /// Windows time zone id shown as a second column of hours in the day and week views.
    pub second_tz: Option<String>,
    /// Windows time zone ids listed in the sidebar's world clock.
    pub world_clock: Vec<String>,
    /// Length of the custom view (the `X` view): days, see [`CUSTOM_LENGTHS`].
    pub custom_days: u32,
    /// "Speedy meetings": new events end 5 (up to 30 min) or 10 minutes early.
    pub speedy: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            window: None,
            view: View::Week,
            week_starts_monday: false,
            use_24h: true,
            show_weekends: true,
            theme: ThemePref::System,
            sidebar: true,
            hour_height: 48.0,
            show_declined: true,
            week_numbers: false,
            default_duration: 60,
            notifications: true,
            notify_every_start: false,
            notify_every_end: false,
            notify_sound: true,
            snooze_minutes: 5,
            labels: default_labels(),
            show_tasks: true,
            default_task_list: None,
            tasks_color: None,
            birthdays_color: None,
            cal_visible: HashMap::new(),
            notify_style: NotifyStyle::Windows,
            popup_pos: PopupPos::BottomRight,
            popup_screen: PopupScreen::Main,
            popup_theme: PopupTheme::App,
            popup_color: [0x0b, 0x57, 0xd0],
            popup_size: PopupSize::Normal,
            popup_rounded: true,
            popup_anim: PopupAnim::Slide,
            popup_timeout: 0,
            popup_wait_fullscreen: true,
            notify_sound_kind: NotifySound::Windows,
            notify_sound_file: String::new(),
            notify_volume: 80,
            notify_repeat: false,
            alt_calendar: AltCalendar::Off,
            second_tz: None,
            world_clock: vec![],
            custom_days: 4,
            speedy: false,
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        data_dir().join("settings.json")
    }
    pub fn load() -> Self {
        read_settings(&Self::path())
    }
    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            write_atomic(&Self::path(), s);
        }
    }
}

/// Last-known calendars and events, so the window shows something instantly on launch.
#[derive(Serialize, Deserialize, Default)]
pub struct Cache {
    pub calendars: Vec<Calendar>,
    pub buckets: Vec<(String, Ym, Vec<Event>)>,
}

impl Cache {
    fn path() -> PathBuf {
        data_dir().join("cache.json")
    }
    pub fn load() -> Self {
        // (nothing to keep if it can't be read: it's all at Google)
        read_text(&Self::path()).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string(self) {
            write_atomic(&Self::path(), s);
        }
    }
    pub fn delete() {
        let _ = std::fs::remove_file(Self::path());
    }
}
