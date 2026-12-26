//! Time zones for the world clock and the secondary time zone, from the list Windows keeps
//! (the same zones as in Windows' Date & time settings), so no time zone database is bundled.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};
use std::ffi::CStr;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx};

pub struct Zone {
    /// Windows' id, e.g. "Pacific Standard Time" (what settings store).
    pub key: String,
    /// "(UTC-08:00) Pacific Time (US & Canada)"
    pub display: String,
    info: DYNAMIC_TIME_ZONE_INFORMATION,
}

// plain data (numbers and fixed arrays), safe to share
unsafe impl Send for Zone {}
unsafe impl Sync for Zone {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

fn display_name(key: &str) -> Option<String> {
    let sub = wide(&format!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Time Zones\\{key}"));
    let val = wide("Display");
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, sub.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
    (r == 0).then(|| from_wide(&buf))
}

/// Every time zone Windows knows, west to east.
pub fn zones() -> &'static [Zone] {
    static ZONES: OnceLock<Vec<Zone>> = OnceLock::new();
    ZONES.get_or_init(|| {
        let mut out = vec![];
        for i in 0.. {
            let mut info: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { EnumDynamicTimeZoneInformation(i, &mut info) } != 0 {
                break;
            }
            let key = from_wide(&info.TimeZoneKeyName);
            let display = display_name(&key).unwrap_or_else(|| key.clone());
            out.push(Zone { key, display, info });
        }
        let now = crate::model::right_now().to_utc();
        out.sort_by_key(|z| (z.offset_at(now), z.display.clone()));
        out
    })
}

pub fn find(key: &str) -> Option<&'static Zone> {
    zones().iter().find(|z| z.key == key)
}

/// A function of ICU. Windows has a copy of it, but only since Windows 10 1903, so it's loaded
/// when it's needed.
fn icu(name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
    let dll = unsafe { LoadLibraryExW(wide("icu.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if dll.is_null() { None } else { unsafe { GetProcAddress(dll, name.as_ptr().cast()) } }
}

/// Windows' id for a zone's usual name: "Asia/Tokyo" is "Tokyo Standard Time".
fn windows_key(iana: &str) -> Option<String> {
    type Lookup = unsafe extern "C" fn(*const u16, i32, *mut u16, i32, *mut i32) -> i32;
    let f: Lookup = unsafe { std::mem::transmute(icu(c"ucal_getWindowsTimeZoneID")?) };
    let (name, mut buf, mut err) = (wide(iana), [0u16; 128], 0);
    let len = unsafe { f(name.as_ptr(), name.len() as i32 - 1, buf.as_mut_ptr(), buf.len() as i32, &mut err) };
    (err <= 0 && len > 0).then(|| from_wide(&buf))
}

/// The other way around.
fn iana(windows: &str) -> Option<String> {
    type Lookup = unsafe extern "C" fn(*const u16, i32, *const u8, *mut u16, i32, *mut i32) -> i32;
    let f: Lookup = unsafe { std::mem::transmute(icu(c"ucal_getTimeZoneIDForWindowsID")?) };
    let (key, mut buf, mut err) = (wide(windows), [0u16; 128], 0);
    let len = unsafe { f(key.as_ptr(), key.len() as i32 - 1, std::ptr::null(), buf.as_mut_ptr(), buf.len() as i32, &mut err) };
    (err <= 0 && len > 0).then(|| from_wide(&buf))
}

/// The usual names of all zones that are called after a place, "America/New_York". (Older names of
/// the same place, too: people know Kolkata by both.)
fn places() -> &'static [String] {
    type Open = unsafe extern "C" fn(i32, *const u8, *const i32, *mut i32) -> *mut std::ffi::c_void;
    type Next = unsafe extern "C" fn(*mut std::ffi::c_void, *mut i32, *mut i32) -> *const std::ffi::c_char;
    type Close = unsafe extern "C" fn(*mut std::ffi::c_void);
    const PARTS: [&str; 9] = ["Africa", "America", "Antarctica", "Asia", "Atlantic", "Australia", "Europe", "Indian", "Pacific"];
    fn read() -> Option<Vec<String>> {
        let open: Open = unsafe { std::mem::transmute(icu(c"ucal_openTimeZoneIDEnumeration")?) };
        let next: Next = unsafe { std::mem::transmute(icu(c"uenum_next")?) };
        let close: Close = unsafe { std::mem::transmute(icu(c"uenum_close")?) };
        let (mut err, mut out) = (0, vec![]);
        let all = unsafe { open(0, std::ptr::null(), std::ptr::null(), &mut err) };
        while err <= 0 && !all.is_null() {
            let id = unsafe { next(all, std::ptr::null_mut(), &mut err) };
            if err > 0 || id.is_null() {
                break;
            }
            let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
            if id.split_once('/').is_some_and(|x| PARTS.contains(&x.0)) {
                out.push(id);
            }
        }
        if !all.is_null() {
            unsafe { close(all) };
        }
        Some(out)
    }
    static PLACES: OnceLock<Vec<String>> = OnceLock::new();
    PLACES.get_or_init(|| read().unwrap_or_default())
}

/// What a zone is called here: the city, if it was chosen by one, or Windows' name for it.
pub fn label(name: &str) -> String {
    match (name.rsplit_once('/'), find_iana(name)) {
        (Some((_, city)), _) => city.replace('_', " "),
        (None, Some(z)) => z.name().into(),
        _ => name.into(),
    }
}

/// Zones for what was typed: a city, or a part of the name Windows has for it. All of Windows' if
/// that's nothing. Each with the text to show and the name to keep.
pub fn search(typed: &str) -> Vec<(String, String)> {
    let typed = typed.to_lowercase();
    let words: Vec<&str> = typed.split_whitespace().collect();
    let fits = |s: &str| words.iter().all(|w| s.to_lowercase().contains(w));
    let mut out: Vec<(String, String)> = vec![];
    if !words.is_empty() {
        let mut cities: Vec<(String, &String)> = places().iter().map(|id| (label(id), id)).filter(|(city, _)| fits(city)).collect();
        // (those that begin with it first; "America/Buenos_Aires" has a longer name as well)
        cities.sort_by_cached_key(|(city, id)| (!city.to_lowercase().starts_with(typed.trim()), city.clone(), id.len()));
        cities.dedup_by(|a, b| a.0 == b.0);
        let shown = |(city, id): (String, &String)| Some((format!("{city}  {}", find_iana(id)?.display.split_inclusive(')').next()?), id.clone()));
        out.extend(cities.into_iter().take(40).filter_map(shown));
    }
    out.extend(zones().iter().filter(|z| fits(&z.display)).map(|z| (z.display.clone(), z.key.clone())));
    out
}

/// A zone's usual name, from whatever a calendar file calls it: that name, Windows' own ("GMT
/// Standard Time" or "(UTC+00:00) Dublin, Edinburgh, Lisbon, London"), or a path that ends with it.
pub fn usual_name(name: &str) -> Option<String> {
    let t = name.trim().trim_matches('/');
    if ["UTC", "GMT", "Etc/UTC", "Etc/GMT"].contains(&t) {
        return Some("UTC".into());
    }
    if let Some(z) = zones().iter().find(|z| z.key.eq_ignore_ascii_case(t) || z.display == t || z.display.split_once(") ").is_some_and(|x| x.1 == t)) {
        return iana(&z.key);
    }
    if find_iana(t).is_some() {
        return Some(t.into());
    }
    t.match_indices('/').map(|(i, _)| &t[i + 1..]).find(|n| n.contains('/') && find_iana(n).is_some()).map(String::from)
}

/// A zone by its usual (IANA) name, "Europe/London", or by Windows' own.
pub fn find_iana(name: &str) -> Option<&'static Zone> {
    static KNOWN: Mutex<Vec<(String, Option<String>)>> = Mutex::new(vec![]);
    if let Some(z) = find(name) {
        return Some(z);
    }
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let key = match known.iter().find(|x| x.0 == name) {
        Some(x) => x.1.clone(),
        None => {
            let key = windows_key(name);
            known.push((name.into(), key.clone()));
            key
        }
    };
    find(&key?)
}

impl Zone {
    /// The wall clock time in this zone at the UTC instant `t`.
    pub fn local(&self, t: DateTime<Utc>) -> NaiveDateTime {
        let st = SYSTEMTIME {
            wYear: t.year() as u16,
            wMonth: t.month() as u16,
            wDayOfWeek: 0,
            wDay: t.day() as u16,
            wHour: t.hour() as u16,
            wMinute: t.minute() as u16,
            wSecond: t.second() as u16,
            wMilliseconds: 0,
        };
        let mut out: SYSTEMTIME = unsafe { std::mem::zeroed() };
        if unsafe { SystemTimeToTzSpecificLocalTimeEx(&self.info, &st, &mut out) } == 0 {
            return t.naive_utc() - chrono::Duration::minutes(self.info.Bias as i64);
        }
        NaiveDate::from_ymd_opt(out.wYear as i32, out.wMonth as u32, out.wDay as u32)
            .and_then(|d| d.and_hms_opt(out.wHour as u32, out.wMinute as u32, out.wSecond as u32))
            .unwrap_or_else(|| t.naive_utc())
    }

    /// The moment clocks in this zone show `t`.
    pub fn moment(&self, t: NaiveDateTime) -> DateTime<Utc> {
        let guess = t.and_utc();
        let first = guess - chrono::Duration::minutes(self.offset_at(guess));
        guess - chrono::Duration::minutes(self.offset_at(first)) // (corrected near a clock change)
    }

    /// Minutes ahead of UTC at `t` (summer time included).
    pub fn offset_at(&self, t: DateTime<Utc>) -> i64 {
        let t = t.with_nanosecond(0).unwrap_or(t); // the conversion works in whole seconds
        (self.local(t) - t.naive_utc()).num_minutes()
    }

    /// The name without the "(UTC+02:00) " in front.
    pub fn name(&self) -> &str {
        self.display.split_once(") ").map_or(&self.display, |(_, n)| n)
    }
}

/// "GMT+02", "GMT-03:30", like the label Google Calendar puts over the hours.
pub fn gmt_label(offset_min: i64) -> String {
    let sign = if offset_min < 0 { '-' } else { '+' };
    let (h, m) = (offset_min.abs() / 60, offset_min.abs() % 60);
    if m == 0 { format!("GMT{sign}{h:02}") } else { format!("GMT{sign}{h:02}:{m:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_knows_the_zones() {
        let z = find("Tokyo Standard Time").expect("Tokyo");
        assert_eq!(z.offset_at(Utc::now()), 9 * 60);
        assert!(z.display.contains("Tokyo"));
        let ny = find("Eastern Standard Time").expect("New York");
        let winter = DateTime::parse_from_rfc3339("2026-01-15T12:00:00Z").unwrap().with_timezone(&Utc);
        let summer = DateTime::parse_from_rfc3339("2026-07-15T12:00:00Z").unwrap().with_timezone(&Utc);
        assert_eq!(ny.offset_at(winter), -5 * 60);
        assert_eq!(ny.offset_at(summer), -4 * 60);
        assert_eq!(gmt_label(-210), "GMT-03:30");
        assert!(zones().len() > 100);
    }

    #[test]
    fn zones_by_city() {
        let first = |t: &str| search(t).into_iter().next();
        assert_eq!(first("new york"), Some(("New York  (UTC-05:00)".into(), "America/New_York".into())));
        assert_eq!(first("tel av"), Some(("Tel Aviv  (UTC+02:00)".into(), "Asia/Tel_Aviv".into())));
        assert!(search("mumbai").iter().any(|x| x.1 == "India Standard Time"), "only Windows has that one");
        assert_eq!(search("Kolkata").iter().filter(|x| x.0.starts_with("Kolkata")).count(), 1);
        assert!(search("olympus mons").is_empty());
        assert_eq!(search(" ").len(), zones().len());
        assert_eq!((label("America/New_York"), label("Tokyo Standard Time")), ("New York".into(), "Osaka, Sapporo, Tokyo".into()));
        // whatever can be chosen is found again
        for (_, name) in search("a").into_iter().chain(search("")) {
            assert!(find_iana(&name).is_some(), "{name}");
        }
    }

    #[test]
    fn zones_by_their_usual_names() {
        let ny = find_iana("America/New_York").expect("New York");
        assert_eq!(ny.key, "Eastern Standard Time");
        assert_eq!(find_iana("Asia/Jerusalem").map(|z| z.key.as_str()), Some("Israel Standard Time"));
        assert_eq!(find_iana("Eastern Standard Time").map(|z| z.key.as_str()), Some("Eastern Standard Time"));
        assert!(find_iana("Mars/Olympus").is_none() && find_iana("").is_none());
        // whatever a file calls it
        for name in ["Asia/Jerusalem", "Israel Standard Time", "(UTC+02:00) Jerusalem", "Jerusalem", "/freeassociation.sourceforge.net/Tzfile/Asia/Jerusalem"] {
            assert_eq!(usual_name(name).as_deref(), Some("Asia/Jerusalem"), "{name}");
        }
        assert_eq!(usual_name("America/Argentina/Buenos_Aires").as_deref(), Some("America/Argentina/Buenos_Aires"));
        assert_eq!(usual_name("Etc/UTC").as_deref(), Some("UTC"));
        assert!(usual_name("").is_none() && usual_name("Mars/Olympus").is_none());
        // there and back, in winter and in summer
        for t in ["2026-01-15T20:00:00", "2026-07-15T20:00:00"] {
            let t: NaiveDateTime = t.parse().unwrap();
            assert_eq!(ny.local(ny.moment(t)), t);
        }
    }
}
