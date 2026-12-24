//! Time zones for the world clock and the secondary time zone, from the list Windows keeps
//! (the same zones as in Windows' Date & time settings), so no time zone database is bundled.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::SYSTEMTIME;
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
        let now = Utc::now();
        out.sort_by_key(|z| (z.offset_at(now), z.display.clone()));
        out
    })
}

pub fn find(key: &str) -> Option<&'static Zone> {
    zones().iter().find(|z| z.key == key)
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
}
