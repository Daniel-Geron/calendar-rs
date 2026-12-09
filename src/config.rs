//! Paths, OAuth client credentials, user settings and the on-disk event cache.

use crate::model::{Calendar, Event, Ym};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("gcal-rs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Writes a file so readers never see it half-written (the background helper reads these files
/// while the app saves them): write a temp file, then rename it over the old one.
pub fn write_atomic(path: &std::path::Path, data: impl AsRef<[u8]>) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, data).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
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

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum ThemePref {
    System,
    Light,
    Dark,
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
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
    pub notify_sound: bool,
    /// Default snooze length offered in notifications (minutes).
    pub snooze_minutes: u32,
    pub labels: Vec<Label>,
    /// Show Google Tasks in the calendar.
    pub show_tasks: bool,
    /// Task list new tasks go to.
    pub default_task_list: Option<String>,
    /// Per-calendar visibility toggled by the user. Missing => use Google's `selected` flag.
    pub cal_visible: HashMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            view: View::Week,
            week_starts_monday: false,
            use_24h: false,
            show_weekends: true,
            theme: ThemePref::System,
            sidebar: true,
            hour_height: 48.0,
            show_declined: true,
            week_numbers: false,
            default_duration: 60,
            notifications: true,
            notify_sound: true,
            snooze_minutes: 5,
            labels: default_labels(),
            show_tasks: true,
            default_task_list: None,
            cal_visible: HashMap::new(),
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        data_dir().join("settings.json")
    }
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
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
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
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
