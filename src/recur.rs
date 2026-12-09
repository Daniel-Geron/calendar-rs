//! RFC 5545 RRULE subset used by Google Calendar's repeat options.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc, Weekday};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum End {
    Never,
    Until(NaiveDate),
    Count(u32),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    /// (n, weekday). n = 0 means "every", 1..=5 the nth, -1 the last.
    pub byday: Vec<(i32, Weekday)>,
    pub bymonthday: Option<i32>,
    pub end: End,
    /// Parts we don't model (WKST, BYMONTH, ...) are carried through unchanged.
    pub extra: Vec<(String, String)>,
}

pub const WEEKDAYS: [Weekday; 7] = [
    Weekday::Sun,
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
];

fn wd_code(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

pub fn wd_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn parse_wd(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

fn ordinal(n: i32) -> &'static str {
    match n {
        1 => "first",
        2 => "second",
        3 => "third",
        4 => "fourth",
        5 => "fifth",
        -1 => "last",
        _ => "",
    }
}

/// Which week of the month `d` falls in (1..=5).
pub fn nth_in_month(d: NaiveDate) -> i32 {
    ((d.day() - 1) / 7 + 1) as i32
}

pub fn is_last_in_month(d: NaiveDate) -> bool {
    (d + Duration::days(7)).month() != d.month()
}

impl Rule {
    pub fn new(freq: Freq) -> Self {
        Rule { freq, interval: 1, byday: vec![], bymonthday: None, end: End::Never, extra: vec![] }
    }

    pub fn parse(line: &str) -> Option<Rule> {
        let body = line.trim().strip_prefix("RRULE:")?;
        let mut r = Rule::new(Freq::Daily);
        let mut have_freq = false;
        for part in body.split(';') {
            let (k, v) = part.split_once('=')?;
            match k {
                "FREQ" => {
                    r.freq = match v {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => return None,
                    };
                    have_freq = true;
                }
                "INTERVAL" => r.interval = v.parse().ok()?,
                "COUNT" => r.end = End::Count(v.parse().ok()?),
                "UNTIL" => {
                    let d = NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()?;
                    // UNTIL is often stored in UTC; convert back to the local date when it has a time.
                    let d = if v.len() > 8 {
                        chrono::NaiveDateTime::parse_from_str(v.trim_end_matches('Z'), "%Y%m%dT%H%M%S")
                            .map(|t| DateTime::<Utc>::from_naive_utc_and_offset(t, Utc).with_timezone(&Local).date_naive())
                            .unwrap_or(d)
                    } else {
                        d
                    };
                    r.end = End::Until(d);
                }
                "BYDAY" => {
                    for item in v.split(',') {
                        let (num, code) = item.split_at(item.len().checked_sub(2)?);
                        let n = if num.is_empty() { 0 } else { num.parse().ok()? };
                        r.byday.push((n, parse_wd(code)?));
                    }
                }
                "BYMONTHDAY" => r.bymonthday = Some(v.parse().ok()?),
                _ => r.extra.push((k.to_string(), v.to_string())),
            }
        }
        have_freq.then_some(r)
    }

    pub fn to_rrule(&self, all_day: bool) -> String {
        let mut parts = vec![format!(
            "FREQ={}",
            match self.freq {
                Freq::Daily => "DAILY",
                Freq::Weekly => "WEEKLY",
                Freq::Monthly => "MONTHLY",
                Freq::Yearly => "YEARLY",
            }
        )];
        if self.interval > 1 {
            parts.push(format!("INTERVAL={}", self.interval));
        }
        if !self.byday.is_empty() {
            let days: Vec<String> = self
                .byday
                .iter()
                .map(|(n, w)| if *n == 0 { wd_code(*w).to_string() } else { format!("{n}{}", wd_code(*w)) })
                .collect();
            parts.push(format!("BYDAY={}", days.join(",")));
        }
        if let Some(d) = self.bymonthday {
            parts.push(format!("BYMONTHDAY={d}"));
        }
        for (k, v) in &self.extra {
            parts.push(format!("{k}={v}"));
        }
        match &self.end {
            End::Never => {}
            End::Count(n) => parts.push(format!("COUNT={n}")),
            End::Until(d) => {
                if all_day {
                    parts.push(format!("UNTIL={}", d.format("%Y%m%d")));
                } else {
                    let end_of_day = crate::model::local_at(*d, 24 * 60 - 1).with_timezone(&Utc);
                    parts.push(format!("UNTIL={}", end_of_day.format("%Y%m%dT%H%M%SZ")));
                }
            }
        }
        format!("RRULE:{}", parts.join(";"))
    }

    /// Does the series starting on `start` (a match itself) have an occurrence on `d`?
    /// COUNT/UNTIL are not checked here.
    fn matches(&self, start: NaiveDate, d: NaiveDate) -> bool {
        if d < start {
            return false;
        }
        let iv = self.interval.max(1) as i64;
        match self.freq {
            Freq::Daily => (d - start).num_days() % iv == 0,
            Freq::Weekly => {
                let weeks = (crate::model::week_start(d, false) - crate::model::week_start(start, false)).num_days() / 7;
                let on = if self.byday.is_empty() { d.weekday() == start.weekday() } else { self.byday.iter().any(|x| x.1 == d.weekday()) };
                weeks % iv == 0 && on
            }
            Freq::Monthly => {
                let months = (d.year() - start.year()) as i64 * 12 + d.month() as i64 - start.month() as i64;
                if months % iv != 0 {
                    return false;
                }
                if let Some(&(n, w)) = self.byday.first().filter(|x| x.0 != 0) {
                    d.weekday() == w && if n == -1 { is_last_in_month(d) } else { nth_in_month(d) == n }
                } else if let Some(md) = self.bymonthday {
                    if md > 0 {
                        d.day() as i32 == md
                    } else {
                        (d + Duration::days((-md) as i64)).month() != d.month() && (d + Duration::days((-md - 1) as i64)).month() == d.month()
                    }
                } else {
                    d.day() == start.day()
                }
            }
            Freq::Yearly => (d.year() - start.year()) as i64 % iv == 0 && d.month() == start.month() && d.day() == start.day(),
        }
    }

    /// Occurrence dates of the series starting on `start`, within [from, to] (inclusive).
    pub fn occurrences(&self, start: NaiveDate, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        let mut out = vec![];
        let mut n = 0u32;
        let mut d = start;
        while d <= to {
            if self.matches(start, d) {
                n += 1;
                match self.end {
                    End::Count(c) if n > c => break,
                    End::Until(u) if d > u => break,
                    _ => {}
                }
                if d >= from {
                    out.push(d);
                }
            }
            d += Duration::days(1);
            if (d - start).num_days() > 366 * 30 {
                break;
            }
        }
        out
    }

    /// True if there is no occurrence after `d`.
    pub fn ends_by(&self, start: NaiveDate, d: NaiveDate) -> bool {
        match self.end {
            End::Never => false,
            End::Until(u) => u <= d,
            End::Count(_) => self.occurrences(start, d + Duration::days(1), d + Duration::days(366 * 5)).is_empty(),
        }
    }

    pub fn describe(&self, start: NaiveDate) -> String {
        let every = |unit: &str, units: &str| {
            if self.interval <= 1 { unit.to_string() } else { format!("Every {} {units}", self.interval) }
        };
        let mut s = match self.freq {
            Freq::Daily => every("Daily", "days"),
            Freq::Weekly => {
                let mut days: Vec<Weekday> = self.byday.iter().map(|x| x.1).collect();
                if days.is_empty() {
                    days.push(start.weekday());
                }
                let weekdays = [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri];
                if self.interval <= 1 && days.len() == 5 && weekdays.iter().all(|w| days.contains(w)) {
                    "Every weekday (Monday to Friday)".to_string()
                } else {
                    days.sort_by_key(|w| w.num_days_from_sunday());
                    let names: Vec<&str> = days.iter().map(|w| wd_name(*w)).collect();
                    format!("{} on {}", every("Weekly", "weeks"), names.join(", "))
                }
            }
            Freq::Monthly => {
                if let Some((n, w)) = self.byday.first().filter(|x| x.0 != 0) {
                    format!("{} on the {} {}", every("Monthly", "months"), ordinal(*n), wd_name(*w))
                } else {
                    let d = self.bymonthday.unwrap_or(start.day() as i32);
                    format!("{} on day {d}", every("Monthly", "months"))
                }
            }
            Freq::Yearly => format!("{} on {}", every("Annually", "years"), start.format("%B %-d")),
        };
        match &self.end {
            End::Never => {}
            End::Count(n) => s.push_str(&format!(", {n} times")),
            End::Until(d) => s.push_str(&format!(", until {}", d.format("%b %-d, %Y"))),
        }
        s
    }
}

/// The repeat options Google offers for an event starting on `d`.
pub fn presets(d: NaiveDate) -> Vec<Rule> {
    let wd = d.weekday();
    let mut out = vec![Rule::new(Freq::Daily)];
    let mut weekly = Rule::new(Freq::Weekly);
    weekly.byday = vec![(0, wd)];
    out.push(weekly);
    let mut monthly_nth = Rule::new(Freq::Monthly);
    monthly_nth.byday = vec![(nth_in_month(d).min(4), wd)];
    out.push(monthly_nth);
    if is_last_in_month(d) {
        let mut last = Rule::new(Freq::Monthly);
        last.byday = vec![(-1, wd)];
        out.push(last);
    }
    let mut monthly_day = Rule::new(Freq::Monthly);
    monthly_day.bymonthday = Some(d.day() as i32);
    out.push(monthly_day);
    out.push(Rule::new(Freq::Yearly));
    let mut weekdays = Rule::new(Freq::Weekly);
    weekdays.byday = [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri]
        .iter()
        .map(|w| (0, *w))
        .collect();
    out.push(weekdays);
    out
}

/// Returns the recurrence lines with every RRULE ended the day before `before`
/// (used for "this and following events").
pub fn truncate(lines: &[String], before: NaiveDate, all_day: bool) -> Vec<String> {
    let last = before - Duration::days(1);
    lines
        .iter()
        .map(|l| {
            if !l.starts_with("RRULE:") {
                return l.clone();
            }
            match Rule::parse(l) {
                Some(mut r) => {
                    r.end = End::Until(last);
                    r.to_rrule(all_day)
                }
                None => {
                    // Unknown rule: strip COUNT/UNTIL by hand and append our own UNTIL.
                    let body: Vec<&str> = l["RRULE:".len()..]
                        .split(';')
                        .filter(|p| !p.starts_with("COUNT=") && !p.starts_with("UNTIL="))
                        .collect();
                    format!("RRULE:{};UNTIL={}", body.join(";"), last.format("%Y%m%d"))
                }
            }
        })
        .collect()
}

/// Rule lines with COUNT removed (a continuation can't know how many are left).
pub fn without_count(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|l| {
            if !l.starts_with("RRULE:") {
                return l.clone();
            }
            let body: Vec<&str> = l["RRULE:".len()..].split(';').filter(|p| !p.starts_with("COUNT=")).collect();
            format!("RRULE:{}", body.join(";"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_describe() {
        let r = Rule::parse("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=5").unwrap();
        assert_eq!(r.interval, 2);
        assert_eq!(r.byday.len(), 2);
        assert_eq!(r.to_rrule(true), "RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=5");
        let d = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        assert_eq!(r.describe(d), "Every 2 weeks on Monday, Wednesday, 5 times");
        let m = Rule::parse("RRULE:FREQ=MONTHLY;BYDAY=-1FR").unwrap();
        assert_eq!(m.byday, vec![(-1, Weekday::Fri)]);
        assert_eq!(m.describe(d), "Monthly on the last Friday");
        assert_eq!(m.to_rrule(false), "RRULE:FREQ=MONTHLY;BYDAY=-1FR");
        let w = Rule::parse("RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;WKST=SU").unwrap();
        assert_eq!(w.describe(d), "Every weekday (Monday to Friday)");
        assert!(w.to_rrule(true).contains("WKST=SU"));
    }

    #[test]
    fn expansion() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let w = Rule::parse("RRULE:FREQ=WEEKLY;BYDAY=MO,WE;COUNT=3").unwrap();
        assert_eq!(w.occurrences(d(12, 7), d(12, 1), d(12, 31)), vec![d(12, 7), d(12, 9), d(12, 14)]);
        let m = Rule::parse("RRULE:FREQ=MONTHLY;BYDAY=2WE").unwrap();
        assert_eq!(m.occurrences(d(12, 9), d(12, 1), d(12, 31)), vec![d(12, 9)]);
        let dd = Rule::parse("RRULE:FREQ=DAILY;INTERVAL=2;UNTIL=20261212").unwrap();
        assert_eq!(dd.occurrences(d(12, 7), d(12, 8), d(12, 31)), vec![d(12, 9), d(12, 11)]);
        assert!(dd.ends_by(d(12, 7), d(12, 12)));
    }

    #[test]
    fn truncation() {
        let lines = vec!["RRULE:FREQ=DAILY;COUNT=10".to_string(), "EXDATE:20261210".to_string()];
        let d = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let t = truncate(&lines, d, true);
        assert_eq!(t[0], "RRULE:FREQ=DAILY;UNTIL=20261208");
        assert_eq!(t[1], "EXDATE:20261210");
        assert_eq!(without_count(&lines)[0], "RRULE:FREQ=DAILY");
    }
}
