//! Calendar/event data model, colors and date/time helpers.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, TimeZone, Timelike};
use egui::Color32;
use serde::{Deserialize, Serialize};

pub use crate::html::strip_html;

pub type Ym = (i32, u32);
pub type EvKey = (String, String); // (calendar id, event id)

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    pub color: [u8; 3],
    pub primary: bool,
    pub writable: bool,
    /// It's yours: you can rename or delete it.
    pub owner: bool,
    /// It has a name of its own in your list.
    pub renamed: bool,
    /// Google's own "selected" flag, used as default visibility.
    pub selected: bool,
    /// IANA time zone, e.g. "Asia/Jerusalem" (needed for recurring events).
    pub time_zone: Option<String>,
    pub default_reminders: Vec<Reminder>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Reminder {
    /// "popup" or "email"
    pub method: String,
    pub minutes: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Attendee {
    pub email: String,
    pub name: Option<String>,
    pub status: String,
    pub is_self: bool,
    pub organizer: bool,
    pub optional: bool,
}

/// A Google Drive file attached to an event.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Attachment {
    pub title: String,
    /// Drive URL (`fileUrl`)
    pub url: String,
    pub mime: String,
    pub file_id: Option<String>,
    pub icon: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Event {
    pub id: String,
    pub cal_id: String,
    pub title: String,
    pub description: String,
    pub location: String,
    pub color_id: Option<String>,
    pub link: Option<String>,
    pub meet: Option<String>,
    pub all_day: bool,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    /// Set on instances of a recurring event: id of the series.
    pub recurring_event_id: Option<String>,
    /// For instances: the start this occurrence originally had in the series.
    pub orig_start: Option<DateTime<Local>>,
    pub attendees: Vec<Attendee>,
    pub organizer: Option<String>,
    pub self_organizer: bool,
    pub use_default_reminders: bool,
    pub reminders: Vec<Reminder>,
    /// "Free" instead of "Busy"
    pub transparent: bool,
    /// "default" | "public" | "private"
    pub visibility: String,
    pub guests_can_modify: bool,
    #[serde(default = "yes")]
    pub guests_can_invite: bool,
    #[serde(default = "yes")]
    pub guests_can_see: bool,
    pub event_type: String,
    pub attachments: Vec<Attachment>,
    /// Added by the day planner (private extended property), so it can be replaced.
    pub planned: bool,
    /// Also notifies when it ends (private extended property, see `remind.rs`).
    pub notify_end: bool,
    /// Whose birthday it is, if its day comes from elsewhere (see `birthdays::whose`).
    pub contact: Option<String>,
}

impl Event {
    pub fn key(&self) -> EvKey {
        (self.cal_id.clone(), self.id.clone())
    }
    pub fn title_or_default(&self) -> String {
        if self.title.trim().is_empty() { "(No title)".into() } else { self.title.clone() }
    }
    pub fn recurring(&self) -> bool {
        self.recurring_event_id.is_some()
    }
    pub fn birthday(&self) -> bool {
        self.event_type == crate::birthdays::BIRTHDAY
    }
    pub fn start_date(&self) -> NaiveDate {
        self.start.date_naive()
    }
    /// Last calendar day this event touches (inclusive).
    pub fn last_date(&self) -> NaiveDate {
        if self.end <= self.start {
            return self.start_date();
        }
        let e = self.end - Duration::nanoseconds(1);
        e.date_naive().max(self.start_date())
    }
    /// All-day or 24h+ events go into the all-day strip / spanning bars.
    pub fn is_long(&self) -> bool {
        self.all_day || (self.end - self.start) >= Duration::hours(24)
    }
    pub fn on_day(&self, d: NaiveDate) -> bool {
        self.start_date() <= d && d <= self.last_date()
    }
    pub fn self_status(&self) -> Option<&str> {
        self.attendees
            .iter()
            .find(|a| a.is_self)
            .map(|a| a.status.as_str())
    }
    pub fn declined(&self) -> bool {
        self.self_status() == Some("declined")
    }
}

// ---------------------------------------------------------------------------
// Colors (Google's current palette)

pub const EVENT_COLORS: [(&str, &str, [u8; 3]); 11] = [
    ("1", "Lavender", [0x79, 0x86, 0xcb]),
    ("2", "Sage", [0x33, 0xb6, 0x79]),
    ("3", "Grape", [0x8e, 0x24, 0xaa]),
    ("4", "Flamingo", [0xe6, 0x7c, 0x73]),
    ("5", "Banana", [0xf6, 0xbf, 0x26]),
    ("6", "Tangerine", [0xf4, 0x51, 0x1e]),
    ("7", "Peacock", [0x03, 0x9b, 0xe5]),
    ("8", "Graphite", [0x61, 0x61, 0x61]),
    ("9", "Blueberry", [0x3f, 0x51, 0xb5]),
    ("10", "Basil", [0x0b, 0x80, 0x43]),
    ("11", "Tomato", [0xd5, 0x00, 0x00]),
];

pub fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

pub fn event_color(id: &str) -> Option<Color32> {
    EVENT_COLORS.iter().find(|c| c.0 == id).map(|c| rgb(c.2))
}

/// The calendar list API still returns the legacy pastel palette; map it to the modern colors
/// shown on calendar.google.com. Custom colors pass through unchanged.
pub fn modern_calendar_color(hex: &str) -> [u8; 3] {
    let h = hex.trim().to_lowercase();
    let mapped = match h.as_str() {
        "#ac725e" => "#795548",
        "#d06b64" => "#e67c73",
        "#f83a22" => "#d50000",
        "#fa573c" => "#f4511e",
        "#ff7537" => "#ef6c00",
        "#ffad46" => "#f09300",
        "#42d692" => "#009688",
        "#16a765" => "#0b8043",
        "#7bd148" => "#7cb342",
        "#b3dc6c" => "#c0ca33",
        "#fbe983" => "#e4c441",
        "#fad165" => "#f6bf26",
        "#92e1c0" => "#33b679",
        "#9fe1e7" => "#039be5",
        "#9fc6e7" => "#4285f4",
        "#4986e7" => "#3f51b5",
        "#9a9cff" => "#7986cb",
        "#b99aff" => "#b39ddb",
        "#c2c2c2" => "#616161",
        "#cabdbf" => "#a79b8e",
        "#cca6ac" => "#ad1457",
        "#f691b2" => "#d81b60",
        "#cd74e6" => "#9e69af",
        "#a47ae2" => "#8e24aa",
        other => other,
    };
    parse_hex(mapped).unwrap_or([0x03, 0x9b, 0xe5])
}

fn parse_hex(h: &str) -> Option<[u8; 3]> {
    let h = h.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

// ---------------------------------------------------------------------------
// Date helpers

pub fn ym_of(d: NaiveDate) -> Ym {
    (d.year(), d.month())
}

pub fn month_start(ym: Ym) -> NaiveDate {
    NaiveDate::from_ymd_opt(ym.0, ym.1, 1).unwrap()
}

pub fn next_ym(ym: Ym) -> Ym {
    if ym.1 == 12 { (ym.0 + 1, 1) } else { (ym.0, ym.1 + 1) }
}

pub fn prev_ym(ym: Ym) -> Ym {
    if ym.1 == 1 { (ym.0 - 1, 12) } else { (ym.0, ym.1 - 1) }
}

/// Months touched by the inclusive date range.
pub fn months_between(a: NaiveDate, b: NaiveDate) -> Vec<Ym> {
    let mut out = vec![];
    let mut m = ym_of(a);
    let last = ym_of(b);
    while m <= last {
        out.push(m);
        m = next_ym(m);
    }
    out
}

pub fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let total = d.year() * 12 + d.month0() as i32 + n;
    let (y, m) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
    let mut day = d.day();
    loop {
        if let Some(x) = NaiveDate::from_ymd_opt(y, m, day) {
            return x;
        }
        day -= 1;
    }
}

pub fn week_start(d: NaiveDate, monday: bool) -> NaiveDate {
    let off = if monday {
        d.weekday().num_days_from_monday()
    } else {
        d.weekday().num_days_from_sunday()
    };
    d - Duration::days(off as i64)
}

/// The number of the week `d` is in: the first one of a year has its first Thursday. (A week that
/// begins on a Sunday has the number of the days after that one.)
pub fn week_nr(d: NaiveDate, monday: bool) -> u32 {
    (week_start(d, monday) + Duration::days(if monday { 3 } else { 4 })).iso_week().week()
}

pub fn is_weekend(d: NaiveDate) -> bool {
    matches!(d.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun)
}

pub fn local_midnight(d: NaiveDate) -> DateTime<Local> {
    local_at(d, 0)
}

/// Local datetime `minutes` after the start of day `d` (DST-gap safe).
pub fn local_at(d: NaiveDate, minutes: i64) -> DateTime<Local> {
    let naive = d.and_hms_opt(0, 0, 0).unwrap() + Duration::minutes(minutes);
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(t) => t,
        chrono::LocalResult::Ambiguous(a, _) => a,
        chrono::LocalResult::None => Local
            .from_local_datetime(&(naive + Duration::hours(1)))
            .earliest()
            .unwrap_or_else(|| Local.from_utc_datetime(&naive)),
    }
}

/// The same time, that many days later.
pub fn days_later(t: &DateTime<Local>, days: i64) -> DateTime<Local> {
    local_at(t.date_naive() + Duration::days(days), minute_of_day(t) as i64)
}

#[cfg(test)]
thread_local! {
    /// What time it is in a test, if it says so.
    pub static NOW: std::cell::Cell<Option<chrono::NaiveDateTime>> = const { std::cell::Cell::new(None) };
}

/// What time it is.
pub fn right_now() -> DateTime<Local> {
    #[cfg(test)]
    if let Some(t) = NOW.get() {
        return Local.from_local_datetime(&t).earliest().unwrap_or_else(|| Local.from_utc_datetime(&t));
    }
    #[cfg(test)]
    return Local::now() + *STARTED;
    #[cfg(not(test))]
    Local::now()
}

/// With GCAL_TEST_TIME=23:50 the tests run as if they had been started at that time today.
#[cfg(test)]
static STARTED: std::sync::LazyLock<Duration> = std::sync::LazyLock::new(|| {
    let Ok(t) = std::env::var("GCAL_TEST_TIME") else { return Duration::zero() };
    let now = Local::now().naive_local();
    now.date().and_time(chrono::NaiveTime::parse_from_str(&t, "%H:%M").expect("GCAL_TEST_TIME=hh:mm")) - now
});

pub fn minute_of_day(t: &DateTime<Local>) -> u32 {
    t.hour() * 60 + t.minute()
}

/// A date in this format, with the year if it isn't this one.
fn with_year(d: NaiveDate, format: &str) -> String {
    let year = if d.year() == right_now().year() { "" } else { ", %Y" };
    d.format(&format!("{format}{year}")).to_string()
}

/// "Friday, December 25"
pub fn long_day(d: NaiveDate) -> String {
    with_year(d, "%A, %B %-d")
}

/// "Fri, Dec 25"
pub fn day_label(d: NaiveDate) -> String {
    with_year(d, "%a, %b %-d")
}

/// "December 25"
pub fn month_day(d: NaiveDate) -> String {
    with_year(d, "%B %-d")
}

/// "Dec 25"
pub fn short_day(d: NaiveDate) -> String {
    with_year(d, "%b %-d")
}

pub fn fmt_minutes(m: u32, h24: bool) -> String {
    let (h, mm) = ((m / 60) % 24, m % 60);
    if h24 {
        return format!("{h:02}:{mm:02}");
    }
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    let ap = if h < 12 { "am" } else { "pm" };
    if mm == 0 { format!("{h12}{ap}") } else { format!("{h12}:{mm:02}{ap}") }
}

pub fn fmt_time(t: &DateTime<Local>, h24: bool) -> String {
    fmt_minutes(minute_of_day(t), h24)
}

/// "9 – 10:30am", "11am – 1pm", "09:00 – 10:30"
pub fn fmt_time_range(s: &DateTime<Local>, e: &DateTime<Local>, h24: bool) -> String {
    let a = fmt_time(s, h24);
    let b = fmt_time(e, h24);
    if !h24 && (s.hour() < 12) == (e.hour() < 12) && s.date_naive() == e.date_naive() {
        let a = a.trim_end_matches("am").trim_end_matches("pm");
        return format!("{a} – {b}");
    }
    format!("{a} – {b}")
}

/// "45 mins", "1 hr", "1 hr 15 mins", "2 days"
pub fn fmt_duration(mins: i64) -> String {
    let part = |n: i64, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
    let (days, hours, m) = (mins / 1440, mins / 60, mins % 60);
    match (mins % 1440, hours, m) {
        (0, ..) if days > 0 => part(days, "day"),
        (_, 0, m) => part(m, "min"),
        (_, h, 0) => part(h, "hr"),
        (_, h, m) => format!("{} {}", part(h, "hr"), part(m, "min")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_weeks() {
        let nr = |m: u32, d: u32, monday: bool| week_nr(NaiveDate::from_ymd_opt(if m > 6 { 2026 } else { 2027 }, m, d).unwrap(), monday);
        // (2026 has 53 weeks)
        assert_eq!([nr(12, 20, false), nr(12, 26, false), nr(12, 27, false), nr(1, 2, false), nr(1, 3, false), nr(1, 9, false)], [52, 52, 53, 53, 1, 1]);
        assert_eq!([nr(12, 21, true), nr(12, 27, true), nr(12, 28, true), nr(1, 3, true), nr(1, 4, true)], [52, 52, 53, 53, 1]);
    }

    #[test]
    fn month_helpers() {
        assert_eq!(next_ym((2026, 12)), (2027, 1));
        assert_eq!(prev_ym((2027, 1)), (2026, 12));
        let a = NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
        let b = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        assert_eq!(months_between(a, b), vec![(2026, 11), (2026, 12), (2027, 1)]);
        assert_eq!(add_months(NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(), 1), NaiveDate::from_ymd_opt(2026, 2, 28).unwrap());
        let wed = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        assert_eq!(week_start(wed, false), NaiveDate::from_ymd_opt(2026, 12, 6).unwrap());
        assert_eq!(week_start(wed, true), NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
    }

    #[test]
    fn time_formatting() {
        assert_eq!(fmt_minutes(0, false), "12am");
        assert_eq!(fmt_minutes(13 * 60 + 30, false), "1:30pm");
        assert_eq!(fmt_minutes(9 * 60 + 5, true), "09:05");
        let d = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        assert_eq!(fmt_time_range(&local_at(d, 9 * 60), &local_at(d, 10 * 60 + 30), false), "9 – 10:30am");
        assert_eq!(fmt_time_range(&local_at(d, 11 * 60), &local_at(d, 13 * 60), false), "11am – 1pm");
        let lengths = [0, 1, 45, 60, 75, 90, 121, 180, 1440, 1500, 2880].map(fmt_duration);
        assert_eq!(lengths, ["0 mins", "1 min", "45 mins", "1 hr", "1 hr 15 mins", "1 hr 30 mins", "2 hrs 1 min", "3 hrs", "1 day", "25 hrs", "2 days"]);
    }

    #[test]
    fn all_day_event_spans() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let e = Event {
            id: "x".into(), cal_id: "c".into(), title: "".into(), description: "".into(), location: "".into(),
            all_day: true, start: local_midnight(d), end: local_midnight(d + Duration::days(3)),
            ..Default::default()
        };
        assert_eq!(e.last_date(), d + Duration::days(2));
        assert!(e.on_day(d + Duration::days(2)));
        assert!(!e.on_day(d + Duration::days(3)));
        assert!(e.is_long());
        assert_eq!(e.title_or_default(), "(No title)");
    }

}

/// True for a plain web address (`http://` or `https://`) that is safe to hand to Windows.
///
/// Links in events, tasks and attachments come from whoever wrote them (anyone can send you an
/// invitation). Windows "opens" any string: a `file:` URL or a path runs the program it points
/// to, and other schemes start whatever app handles them. So only web links are opened.
pub fn is_web_link(url: &str) -> bool {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    match rest {
        Some(r) => !r.is_empty() && !r.starts_with(['/', '\\']) && !u.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '"'),
        None => false,
    }
}

/// Web links in an event description (plain text or HTML, including `href`s that the shown
/// text hides), in order, without duplicates. Only links [`is_web_link`] accepts.
pub fn find_links(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let lower = text.to_ascii_lowercase();
    let mut i = 0;
    while let Some(p) = lower[i..].find("http").map(|p| p + i) {
        let end = text[p..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>')).map_or(text.len(), |e| p + e);
        let mut url = text[p..end].replace("&amp;", "&");
        while url.ends_with(['.', ',', ')', ';', ':', '!', '?', ']']) {
            url.pop();
        }
        i = end.max(p + 4);
        if is_web_link(&url) && !out.contains(&url) {
            out.push(url);
        }
        if out.len() >= 10 {
            break;
        }
    }
    out
}

/// Opens a link from event/task data in the browser, if it's a web link (see [`is_web_link`]).
pub fn open_web(url: &str) -> bool {
    if !is_web_link(url) {
        return false;
    }
    crate::outside::open(url.trim())
}

#[cfg(test)]
mod link_tests {
    use super::is_web_link;

    #[test]
    fn links_in_descriptions() {
        let d = r#"Notes: see https://example.com/a?b=1&amp;c=2. Also <a href="https://zoom.us/j/123">Join</a> (http://x.io/p), https://example.com/a?b=1&c=2 again; file:///C:/x.exe"#;
        assert_eq!(super::find_links(d), vec!["https://example.com/a?b=1&c=2", "https://zoom.us/j/123", "http://x.io/p"]);
        assert!(super::find_links("no links, just http talk").is_empty());
    }

    #[test]
    fn only_web_links_open() {
        for ok in ["https://meet.google.com/abc-defg-hij", "http://example.com/a?b=c&d=%20", "HTTPS://Drive.Google.com/file/d/x/view"] {
            assert!(is_web_link(ok), "{ok}");
        }
        for bad in [
            "file:///C:/Windows/System32/calc.exe",
            r"C:\Windows\System32\calc.exe",
            r"\\server\share\evil.exe",
            "httpevil.exe",
            "http:evil",
            "https://",
            "https:///C:/evil.exe",
            r"https://\\server\x",
            "ms-settings:privacy",
            "javascript:alert(1)",
            "https://a.com/\" calc",
            "https://a.com/ x",
            "",
        ] {
            assert!(!is_web_link(bad), "{bad}");
        }
    }
}
