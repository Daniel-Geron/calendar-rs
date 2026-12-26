//! RFC 5545 RRULE subset used by Google Calendar's repeat options.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc, Weekday};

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

/// Whose days a series is about: its rule says "Mondays", and Monday is not the same everywhere.
pub enum Place {
    /// This PC's time zone.
    Here,
    There(&'static crate::tz::Zone),
}

impl Place {
    /// A time zone by its usual name (Europe/London), as events have it.
    pub fn of(zone: Option<&str>) -> Place {
        zone.and_then(crate::tz::find_iana).map_or(Place::Here, Place::There)
    }

    /// What clocks there show at that moment.
    pub fn clock(&self, t: DateTime<Utc>) -> NaiveDateTime {
        match self {
            Place::Here => t.with_timezone(&Local).naive_local(),
            Place::There(z) => z.local(t),
        }
    }

    /// The moment clocks there show that.
    pub fn moment(&self, t: NaiveDateTime) -> DateTime<Utc> {
        match self {
            Place::Here => crate::model::local_at(t.date(), (t.hour() * 60 + t.minute()) as i64).to_utc() + Duration::seconds(t.second() as i64),
            Place::There(z) => z.moment(t),
        }
    }

    /// The end of a day, the way UNTIL has it.
    pub fn end_of(&self, d: NaiveDate, all_day: bool) -> String {
        if all_day { d.format("%Y%m%d").to_string() } else { self.moment(d.and_hms_opt(23, 59, 0).unwrap_or_default()).format("%Y%m%dT%H%M%SZ").to_string() }
    }
}

impl Rule {
    pub fn new(freq: Freq) -> Self {
        Rule { freq, interval: 1, byday: vec![], bymonthday: None, end: End::Never, extra: vec![] }
    }

    pub fn parse(line: &str) -> Option<Rule> {
        Rule::parse_in(line, &Place::Here)
    }

    /// Reads a rule about the days in `place`.
    pub fn parse_in(line: &str, place: &Place) -> Option<Rule> {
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
                        NaiveDateTime::parse_from_str(v.trim_end_matches('Z'), "%Y%m%dT%H%M%S")
                            .map(|t| place.clock(t.and_utc()).date())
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
        self.to_rrule_in(all_day, &Place::Here)
    }

    pub fn to_rrule_in(&self, all_day: bool, place: &Place) -> String {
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
            End::Until(d) => parts.push(format!("UNTIL={}", place.end_of(*d, all_day))),
        }
        format!("RRULE:{}", parts.join(";"))
    }

    /// The first day of the week `d` is in: "every 2 weeks on Sunday and Wednesday" depends on
    /// what weeks start with. (On Mondays, if the rule doesn't say.)
    fn week(&self, d: NaiveDate) -> NaiveDate {
        let first = self.extra.iter().find(|x| x.0 == "WKST").and_then(|x| parse_wd(&x.1));
        d.week(first.unwrap_or(Weekday::Mon)).first_day()
    }

    /// Whether it matters what weeks start with.
    fn by_weeks(&self) -> bool {
        self.freq == Freq::Weekly && self.interval > 1 && self.byday.len() > 1
    }

    /// Says what weeks start with, if that matters.
    pub fn with_weeks(mut self, monday: bool) -> Rule {
        if self.by_weeks() && !self.extra.iter().any(|x| x.0 == "WKST") {
            self.extra.push(("WKST".into(), wd_code(if monday { Weekday::Mon } else { Weekday::Sun }).into()));
        }
        self
    }

    /// The same rule the way the repeat options here have it. (Other apps leave out what the day
    /// it starts on says anyway, or say that twice.)
    pub fn usual(mut self, start: NaiveDate) -> Rule {
        self.byday.sort_by_key(|x| x.1.num_days_from_sunday());
        match self.freq {
            Freq::Weekly if self.byday.is_empty() => self.byday = vec![(0, start.weekday())],
            Freq::Monthly if self.byday.is_empty() && self.bymonthday.is_none() => self.bymonthday = Some(start.day() as i32),
            Freq::Yearly if !self.last_of_month() => {
                self.bymonthday = None;
                self.extra.retain(|x| x.0 != "BYMONTH");
            }
            _ => {}
        }
        if !self.by_weeks() {
            self.extra.retain(|x| x.0 != "WKST");
        }
        self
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
                let weeks = (self.week(d) - self.week(start)).num_days() / 7;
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
            Freq::Yearly => {
                let day = if self.last_of_month() { (d + Duration::days(1)).day() == 1 } else { d.day() == start.day() };
                (d.year() - start.year()) as i64 % iv == 0 && d.month() == start.month() && day
            }
        }
    }

    /// Every year on the last day of a month, like birthdays on February 29.
    fn last_of_month(&self) -> bool {
        self.freq == Freq::Yearly && self.bymonthday == Some(-1) && self.extra.iter().any(|x| x.0 == "BYMONTH")
    }

    /// Occurrence dates of the series starting on `start`, within [from, to] (inclusive).
    pub fn occurrences(&self, start: NaiveDate, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        let mut out = vec![];
        let mut n = 0u32;
        // (only "N times" has to be counted from the first one)
        let mut d = if matches!(self.end, End::Count(_)) { start } else { start.max(from) };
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
        }
        out
    }

    /// `matches` knows everything that's in the rule. (Google's own repeat options are all like
    /// that, but a series can come from elsewhere.)
    pub fn understood(&self) -> bool {
        // (a yearly one from another app also says the date it starts on)
        let extra = |x: &(String, String)| x.0 == "WKST" || self.freq == Freq::Yearly && x.0 == "BYMONTH" && x.1.parse::<u32>().is_ok();
        let plain = self.extra.iter().all(extra) && (self.byday.is_empty() || self.bymonthday.is_none());
        let weekdays_only = self.byday.iter().all(|x| x.0 == 0);
        plain
            && match self.freq {
                Freq::Daily => self.byday.is_empty() && self.bymonthday.is_none(),
                Freq::Yearly => self.byday.is_empty() && (self.bymonthday.is_none_or(|d| d > 0) || self.last_of_month()),
                Freq::Weekly => weekdays_only && self.bymonthday.is_none(),
                Freq::Monthly => self.byday.is_empty() || self.byday.len() == 1 && matches!(self.byday[0].0, -1 | 1..=5),
            }
    }

    /// The first day from `d` on that the rule is about: "every Monday" from a Thursday on begins
    /// on the next Monday. (`d` itself if it's one, or if that's hard to tell.)
    pub fn first_from(&self, d: NaiveDate) -> NaiveDate {
        let every = Rule { interval: 1, end: End::Never, ..self.clone() };
        if self.byday.is_empty() && self.bymonthday.is_none() || !every.understood() || self.freq == Freq::Yearly {
            return d;
        }
        // (day 31 can be two months away)
        (0..100).map(|i| d + Duration::days(i)).find(|x| every.matches(d, *x)).unwrap_or(d)
    }

    /// The first day from `from` on of a series that has one on `on`, too: "every 2 weeks" from
    /// that Monday on, and before it.
    pub fn first_with(&self, on: NaiveDate, from: NaiveDate) -> NaiveDate {
        let endless = Rule { end: End::Never, ..self.clone() };
        if !endless.understood() {
            return from;
        }
        let on = self.first_from(on);
        from.iter_days().take_while(|d| *d < on).find(|d| endless.matches(*d, *d) && endless.matches(*d, on)).unwrap_or(on)
    }

    /// The day in that month this monthly or yearly rule is about; `day` if it doesn't say.
    fn day_in(&self, (y, m): (i32, u32), day: u32) -> Option<NaiveDate> {
        let first = NaiveDate::from_ymd_opt(y, m, 1)?;
        let last = crate::model::add_months(first, 1) - Duration::days(1);
        if let Some(&(n, w)) = self.byday.first().filter(|x| x.0 != 0) {
            let i = (w.num_days_from_monday() + 7 - first.weekday().num_days_from_monday()) % 7;
            let d = first + Duration::days(i as i64 + 7 * (n.max(1) as i64 - 1));
            return if n == -1 { (0..5).map(|k| d + Duration::days(7 * k)).take_while(|x| *x <= last).last() } else { Some(d).filter(|x| *x <= last) };
        }
        match self.bymonthday {
            Some(md) if md < 0 => Some(last + Duration::days(md as i64 + 1)).filter(|x| *x >= first),
            Some(md) => NaiveDate::from_ymd_opt(y, m, md as u32),
            None => NaiveDate::from_ymd_opt(y, m, day),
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
                    let day = match self.bymonthday.unwrap_or(start.day() as i32) {
                        -1 => "the last day".to_string(),
                        d if d < 0 => format!("day {} from the end", -d),
                        d => format!("day {d}"),
                    };
                    format!("{} on {day}", every("Monthly", "months"))
                }
            }
            Freq::Yearly if self.last_of_month() => format!("{} on the last day of {}", every("Annually", "years"), start.format("%B")),
            Freq::Yearly => format!("{} on {}", every("Annually", "years"), start.format("%B %-d")),
        };
        match &self.end {
            End::Never => {}
            End::Count(1) => s.push_str(", once"),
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
    // (not every month has a fifth Monday: that's the last one)
    if nth_in_month(d) < 5 {
        let mut nth = Rule::new(Freq::Monthly);
        nth.byday = vec![(nth_in_month(d), wd)];
        out.push(nth);
    }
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

/// One occurrence of a series went to another day, and all of the series goes along.
#[derive(Clone, Debug, PartialEq)]
pub struct Moved {
    pub rule: Rule,
    /// The day it starts on now.
    pub start: NaiveDate,
    from: NaiveDate,
    to: NaiveDate,
}

/// Moves the series that starts on `start` along with its occurrence on `from`, which goes to
/// `to`. If it's on several days a week only that one moves: a class on Mondays and Wednesdays
/// whose Wednesday goes to Thursday is on Mondays and Thursdays then. None if the rule is more
/// than we can work out.
pub fn moved(rule: &Rule, start: NaiveDate, from: NaiveDate, to: NaiveDate) -> Option<Moved> {
    let mut m = Moved { rule: rule.clone(), start, from, to };
    if from == to {
        return Some(m);
    }
    // (every 2 weeks on several days: the others would have to go to another week, too)
    if !rule.understood() || rule.by_weeks() && rule.week(from) != rule.week(to) {
        return None;
    }
    let r = &mut m.rule;
    match r.freq {
        Freq::Daily => {}
        Freq::Weekly if r.byday.len() > 1 => {
            r.byday.retain(|x| x.1 != from.weekday() && x.1 != to.weekday());
            r.byday.push((0, to.weekday()));
            r.byday.sort_by_key(|x| x.1.num_days_from_sunday());
            if !rule.byday.iter().any(|x| x.1 == from.weekday()) {
                return None; // (that one isn't where the rule puts it)
            }
        }
        Freq::Weekly => r.byday.iter_mut().for_each(|x| x.1 = to.weekday()),
        Freq::Monthly | Freq::Yearly => {
            if let Some(x) = r.byday.first_mut() {
                // (not every month has a fifth one)
                let n = if x.0 == -1 && is_last_in_month(to) || nth_in_month(to) == 5 { -1 } else { nth_in_month(to) };
                *x = (n, to.weekday());
            }
            if let Some(d) = &mut r.bymonthday {
                let last = (to + Duration::days(1)).month() != to.month();
                *d = if *d == -1 && last { -1 } else { to.day() as i32 };
            }
            r.extra.iter_mut().filter(|x| x.0 == "BYMONTH").for_each(|x| x.1 = to.month().to_string());
        }
    }
    let endless = Rule { end: End::Never, ..rule.clone() };
    // the last one goes along, too
    if let End::Until(u) = rule.end {
        let last = endless.occurrences(start, u - Duration::days(366 * 4 * rule.interval.max(1) as i64), u).last().copied();
        let end = match last {
            _ if rule.freq == Freq::Daily && rule.interval <= 1 => u,
            Some(l) if rule.byday.len() > 1 => u.max(m.date(l)),
            Some(l) => m.date(l),
            None => u,
        };
        m.rule.end = End::Until(end);
    }
    m.start = match rule.freq {
        // every day is still every day
        Freq::Daily if rule.interval <= 1 && from != start => start,
        Freq::Daily => start + (to - from),
        Freq::Weekly => endless.occurrences(start, start, start + Duration::days(6)).into_iter().map(|d| m.date(d)).min().unwrap_or(start),
        Freq::Monthly | Freq::Yearly => m.month_from(start),
    };
    Some(m)
}

impl Moved {
    /// Where its occurrence on `d` goes.
    pub fn date(&self, d: NaiveDate) -> NaiveDate {
        let by = self.to - self.from;
        match self.rule.freq {
            Freq::Daily if self.rule.interval <= 1 => d,
            Freq::Weekly if self.rule.byday.len() > 1 && d.weekday() != self.from.weekday() => d,
            Freq::Daily | Freq::Weekly => d + by,
            Freq::Monthly | Freq::Yearly => self.rule.day_in(self.month(d, 0), self.to.day()).unwrap_or(d + by),
        }
    }

    /// The month an occurrence on `d` goes to, or a later one.
    fn month(&self, d: NaiveDate, later: i32) -> (i32, u32) {
        let n = |d: NaiveDate| d.year() * 12 + d.month0() as i32;
        let m = n(d) + n(self.to) - n(self.from) + later;
        (m.div_euclid(12), m.rem_euclid(12) as u32 + 1)
    }

    /// The first day of the moved series, if that of the old one was `d`. (There's no February 30.)
    fn month_from(&self, d: NaiveDate) -> NaiveDate {
        let step = self.rule.interval.max(1) as i32 * if self.rule.freq == Freq::Yearly { 12 } else { 1 };
        (0..12).find_map(|k| self.rule.day_in(self.month(d, k * step), self.to.day())).unwrap_or(d + (self.to - self.from))
    }
}

/// The recurrence lines with every rule ending the day before `before`, as they have to be before
/// "this and following events".
pub fn truncate(lines: &[String], before: NaiveDate, all_day: bool, place: &Place) -> Vec<String> {
    let until = place.end_of(before - Duration::days(1), all_day);
    lines
        .iter()
        .map(|l| {
            let Some(rule) = l.strip_prefix("RRULE:") else { return l.clone() };
            let rest: Vec<&str> = rule.split(';').filter(|p| !p.starts_with("COUNT=") && !p.starts_with("UNTIL=")).collect();
            format!("RRULE:{};UNTIL={until}", rest.join(";"))
        })
        .collect()
}

/// Changes the dates in an EXDATE or RDATE line (days a series skips, or has on top): `f` says
/// where a day goes. `at`: what time the occurrences are at then, and where (None: all day).
pub fn redate(line: &str, place: &Place, at: Option<(NaiveTime, &Place)>, f: impl Fn(NaiveDate) -> NaiveDate) -> String {
    let Some((name, days)) = line.split_once(':').and_then(|(head, _)| Some((head.split(';').next()?, dates_of(line, place)))) else { return line.into() };
    let days: Vec<String> = days
        .into_iter()
        .map(f)
        .map(|d| match at {
            Some((t, there)) => there.moment(d.and_time(t)).format("%Y%m%dT%H%M%SZ").to_string(),
            None => d.format("%Y%m%d").to_string(),
        })
        .collect();
    format!("{name}{}:{}", if at.is_none() { ";VALUE=DATE" } else { "" }, days.join(","))
}

/// The days in an EXDATE or RDATE line.
pub fn dates_of(line: &str, place: &Place) -> Vec<NaiveDate> {
    // (a time zone's name can be quoted, with a colon in it)
    let Some((head, vals)) = line.rsplit_once(':') else { return vec![] };
    let zone = head.split(';').find_map(|p| p.strip_prefix("TZID=")).map(|z| z.trim_matches('"'));
    vals.split(',')
        .filter_map(|v| {
            let v = v.trim();
            let time = |s: &str| NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%S").ok();
            match (v.strip_suffix('Z'), zone) {
                (Some(utc), _) => time(utc).map(|t| place.clock(t.and_utc()).date()),
                // (the same zone as the series almost always, so its days are the same)
                (None, Some(z)) if v.len() > 8 => time(v).map(|t| match Place::of(Some(z)) {
                    Place::Here => t.date(),
                    there => place.clock(there.moment(t)).date(),
                }),
                _ => NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok(),
            }
        })
        .collect()
}

/// The other part of that series: the rule lines from its occurrence on `from` on, when it began
/// on `start`. COUNT is how many there are in all, so the rest has fewer. (Without a COUNT if
/// that's a rule we can't count.)
pub fn rest_of(lines: &[String], start: NaiveDate, from: NaiveDate) -> Vec<String> {
    lines
        .iter()
        .map(|l| {
            let Some(body) = l.strip_prefix("RRULE:") else { return l.clone() };
            let left = Rule::parse(l).filter(Rule::understood).and_then(|r| match r.end {
                End::Count(n) => Some(n.saturating_sub(r.occurrences(start, start, from - Duration::days(1)).len() as u32).max(1)),
                _ => None,
            });
            let count = left.map(|n| format!("COUNT={n}"));
            let parts = body.split(';').filter_map(|p| if p.starts_with("COUNT=") { count.as_deref() } else { Some(p) });
            format!("RRULE:{}", parts.collect::<Vec<_>>().join(";"))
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
    }

    #[test]
    fn truncation() {
        let lines = vec!["RRULE:FREQ=DAILY;COUNT=10".to_string(), "EXDATE:20261210".to_string()];
        let d = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let t = truncate(&lines, d, true, &Place::Here);
        assert_eq!(t[0], "RRULE:FREQ=DAILY;UNTIL=20261208");
        assert_eq!(t[1], "EXDATE:20261210");
        // two are gone by then
        assert_eq!(rest_of(&lines, NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(), d), ["RRULE:FREQ=DAILY;COUNT=8", "EXDATE:20261210"]);
    }

    /// Moves a series and says what it's like afterwards.
    fn goes(rule: &str, start: NaiveDate, from: NaiveDate, to: NaiveDate) -> Option<(String, NaiveDate)> {
        moved(&Rule::parse(&format!("RRULE:{rule}")).unwrap(), start, from, to).map(|m| (m.rule.to_rrule(true)["RRULE:".len()..].to_string(), m.start))
    }

    #[test]
    fn a_series_goes_along_with_one_of_its_days() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let some = |rule: &str, start| Some((rule.to_string(), start));
        // Mondays become Tuesdays, from the first one on
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO", d(12, 7), d(12, 21), d(12, 22)), some("FREQ=WEEKLY;BYDAY=TU", d(12, 8)));
        assert_eq!(goes("FREQ=WEEKLY", d(12, 7), d(12, 21), d(12, 18)), some("FREQ=WEEKLY", d(12, 4)));
        // the last one too
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO;UNTIL=20261230", d(12, 7), d(12, 21), d(12, 23)), some("FREQ=WEEKLY;BYDAY=WE;UNTIL=20261230", d(12, 9)));
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO;UNTIL=20261228", d(12, 7), d(12, 21), d(12, 23)), some("FREQ=WEEKLY;BYDAY=WE;UNTIL=20261230", d(12, 9)));
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO;COUNT=4", d(12, 7), d(12, 21), d(12, 23)), some("FREQ=WEEKLY;BYDAY=WE;COUNT=4", d(12, 9)));
        // of several days only that one: Monday, Wednesday, Friday, and Wednesday goes to Thursday
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO,WE,FR", d(12, 7), d(12, 16), d(12, 17)), some("FREQ=WEEKLY;BYDAY=MO,TH,FR", d(12, 7)));
        // ...the first one: then the second one is the first
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO,WE", d(12, 7), d(12, 14), d(12, 18)), some("FREQ=WEEKLY;BYDAY=WE,FR", d(12, 9)));
        assert_eq!(goes("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE", d(12, 7), d(12, 23), d(12, 24)), some("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH", d(12, 7)));
        // ...to a day that has one already
        assert_eq!(goes("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR", d(12, 7), d(12, 14), d(12, 15)), some("FREQ=WEEKLY;BYDAY=TU,WE,TH,FR", d(12, 8)));
        // every day stays every day, unless it's the first one
        assert_eq!(goes("FREQ=DAILY;UNTIL=20261220", d(12, 7), d(12, 10), d(12, 11)), some("FREQ=DAILY;UNTIL=20261220", d(12, 7)));
        assert_eq!(goes("FREQ=DAILY", d(12, 7), d(12, 7), d(12, 9)), some("FREQ=DAILY", d(12, 9)));
        assert_eq!(goes("FREQ=DAILY;INTERVAL=3;UNTIL=20261213", d(12, 7), d(12, 10), d(12, 11)), some("FREQ=DAILY;INTERVAL=3;UNTIL=20261214", d(12, 8)));
        // by the day of the month, or by the weekday in it
        assert_eq!(goes("FREQ=MONTHLY;BYMONTHDAY=15", d(1, 15), d(12, 15), d(12, 17)), some("FREQ=MONTHLY;BYMONTHDAY=17", d(1, 17)));
        assert_eq!(goes("FREQ=MONTHLY", d(1, 15), d(12, 15), d(12, 17)), some("FREQ=MONTHLY", d(1, 17)));
        assert_eq!(goes("FREQ=MONTHLY;BYDAY=2TU", d(1, 13), d(12, 8), d(12, 9)), some("FREQ=MONTHLY;BYDAY=2WE", d(1, 14)));
        assert_eq!(goes("FREQ=MONTHLY;BYDAY=2TU;UNTIL=20261208", d(9, 8), d(10, 13), d(10, 14)), some("FREQ=MONTHLY;BYDAY=2WE;UNTIL=20261209", d(9, 9)));
        assert_eq!(goes("FREQ=MONTHLY;BYDAY=-1FR", d(1, 30), d(11, 27), d(11, 30)), some("FREQ=MONTHLY;BYDAY=-1MO", d(1, 26)));
        assert_eq!(goes("FREQ=MONTHLY;BYDAY=4FR", d(1, 23), d(12, 25), d(12, 31)), some("FREQ=MONTHLY;BYDAY=-1TH", d(1, 29)));
        // the last day of the month to the first of the next
        assert_eq!(goes("FREQ=MONTHLY;BYMONTHDAY=31", d(1, 31), d(10, 31), d(11, 1)), some("FREQ=MONTHLY;BYMONTHDAY=1", d(2, 1)));
        assert_eq!(goes("FREQ=MONTHLY;BYMONTHDAY=-1", d(1, 31), d(11, 30), d(11, 28)), some("FREQ=MONTHLY;BYMONTHDAY=28", d(1, 28)));
        // there's no February 31
        assert_eq!(goes("FREQ=MONTHLY;BYMONTHDAY=3", d(2, 3), d(3, 3), d(3, 31)), some("FREQ=MONTHLY;BYMONTHDAY=31", d(3, 31)));
        let year = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        assert_eq!(goes("FREQ=YEARLY", year(2019, 12, 24), d(12, 24), d(12, 26)), some("FREQ=YEARLY", year(2019, 12, 26)));
        assert_eq!(goes("FREQ=YEARLY;BYMONTH=12;BYMONTHDAY=31", year(2019, 12, 31), d(12, 31), year(2027, 1, 1)).unwrap(), ("FREQ=YEARLY;BYMONTHDAY=1;BYMONTH=1".into(), year(2020, 1, 1)));
        // not something to guess about
        assert_eq!(goes("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1", d(1, 30), d(11, 30), d(11, 29)), None);
        assert_eq!(goes("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE", d(12, 7), d(12, 21), d(12, 18)), None);
        assert!(goes("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE", d(12, 7), d(12, 21), d(12, 21)).is_some());
    }

    #[test]
    fn moved_series_have_as_many_days() {
        // whatever one day does, all the others do
        let start = NaiveDate::from_ymd_opt(2026, 1, 13).unwrap(); // the second Tuesday
        let until = start + Duration::days(700);
        for rule in ["FREQ=WEEKLY;BYDAY=TU", "FREQ=WEEKLY;INTERVAL=3", "FREQ=DAILY;INTERVAL=4", "FREQ=MONTHLY;BYDAY=2TU", "FREQ=MONTHLY;BYMONTHDAY=13", "FREQ=MONTHLY;INTERVAL=2"] {
            for by in -6..=6 {
                let old = Rule { end: End::Until(until), ..Rule::parse(&format!("RRULE:{rule}")).unwrap() };
                let days = old.occurrences(start, start, until);
                let from = days[days.len() / 2];
                let m = moved(&old, start, from, from + Duration::days(by)).unwrap();
                let now = m.rule.occurrences(m.start, m.start - Duration::days(9), until + Duration::days(99));
                assert_eq!(now.len(), days.len(), "{rule} by {by}: {now:?}");
                assert!(now.contains(&(from + Duration::days(by))), "{rule} by {by}");
                assert_eq!(now, days.iter().map(|d| m.date(*d)).collect::<Vec<_>>(), "{rule} by {by}");
                assert_eq!(now[0], m.start, "{rule} by {by}: it starts with one of its days");
            }
        }
    }

    #[test]
    fn a_series_starts_on_one_of_its_days() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let first = |rule: &str, from| Rule::parse(&format!("RRULE:{rule}")).unwrap().first_from(from);
        assert_eq!(first("FREQ=WEEKLY;BYDAY=MO,WE", d(12, 24)), d(12, 28));
        assert_eq!(first("FREQ=WEEKLY;INTERVAL=2;BYDAY=TH", d(12, 24)), d(12, 24));
        assert_eq!(first("FREQ=MONTHLY;BYDAY=2TU", d(12, 24)), NaiveDate::from_ymd_opt(2027, 1, 12).unwrap());
        assert_eq!(first("FREQ=MONTHLY;BYMONTHDAY=31", d(9, 2)), d(10, 31));
        assert_eq!(first("FREQ=DAILY;INTERVAL=2", d(12, 24)), d(12, 24));
        assert_eq!(first("FREQ=YEARLY", d(12, 24)), d(12, 24));
        // a series since December 1 repeats in another way, chosen on its December 24
        let with = |rule: &str| Rule::parse(&format!("RRULE:{rule}")).unwrap().first_with(d(12, 24), d(12, 1));
        assert_eq!(with("FREQ=YEARLY"), d(12, 24));
        assert_eq!(with("FREQ=DAILY;INTERVAL=5"), d(12, 4));
        assert_eq!(with("FREQ=DAILY;COUNT=3"), d(12, 1));
        assert_eq!(with("FREQ=WEEKLY;BYDAY=TH"), d(12, 3));
        assert_eq!(with("FREQ=WEEKLY;INTERVAL=2;BYDAY=TH"), d(12, 10));
        assert_eq!(with("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH"), d(12, 7));
        assert_eq!(with("FREQ=MONTHLY;INTERVAL=3;BYMONTHDAY=24"), d(12, 24));
        // (it's a Thursday, so the next one is on the 29th)
        assert_eq!(with("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU"), d(12, 1));
        let far = |rule: &str| Rule::parse(&format!("RRULE:{rule}")).unwrap().first_with(d(12, 24), d(1, 1));
        assert_eq!(far("FREQ=MONTHLY;INTERVAL=3;BYMONTHDAY=24"), d(3, 24));
        assert_eq!(far("FREQ=MONTHLY;BYDAY=4TH"), d(1, 22));
    }

    #[test]
    fn every_two_weeks() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let on = |rule: &str, start| Rule::parse(&format!("RRULE:{rule}")).unwrap().occurrences(start, d(12, 1), d(12, 31));
        // from Wednesday on: is Sunday in the same week, or in the one before it?
        assert_eq!(on("FREQ=WEEKLY;INTERVAL=2;BYDAY=SU,WE", d(12, 9)), [d(12, 9), d(12, 13), d(12, 23), d(12, 27)]);
        assert_eq!(on("FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=SU,WE", d(12, 9)), [d(12, 9), d(12, 20), d(12, 23)]);
        let r = Rule::parse("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=SU,WE").unwrap();
        assert_eq!(r.clone().with_weeks(false).to_rrule(true), "RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=SU,WE;WKST=SU");
        assert_eq!(r.clone().with_weeks(false).with_weeks(true), r.with_weeks(false));
        // that's nothing to talk about for just one day
        let r = Rule::parse("RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=SU").unwrap();
        assert_eq!(r.clone().with_weeks(false), r);
    }

    #[test]
    fn rules_from_other_apps() {
        // Thursday, December 24
        let d = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let usual = |rule: &str| Rule::parse(&format!("RRULE:{rule}")).unwrap().usual(d);
        for same in ["FREQ=WEEKLY", "FREQ=WEEKLY;WKST=SU;BYDAY=TH", "FREQ=MONTHLY", "FREQ=YEARLY;BYMONTH=12;BYMONTHDAY=24", "FREQ=WEEKLY;BYDAY=FR,MO,TH,TU,WE", "FREQ=MONTHLY;WKST=MO;BYDAY=4TH", "FREQ=DAILY;WKST=SU"] {
            assert!(presets(d).contains(&usual(same)), "{same}: {:?}", usual(same));
        }
        assert_eq!(usual("FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=WE,SU").to_rrule(true), "RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=SU,WE;WKST=SU");
    }

    #[test]
    fn repeat_options() {
        // every option is about that day, so nothing goes elsewhere when it's chosen
        for i in 0..800 {
            let d = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + Duration::days(i);
            let work_day = !matches!(d.weekday(), Weekday::Sat | Weekday::Sun);
            for r in presets(d).iter().filter(|r| r.byday.len() < 5 || work_day) {
                assert_eq!(r.first_from(d), d, "{}", r.describe(d));
                assert!(r.understood());
            }
        }
    }

    #[test]
    fn old_series_still_go_on() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        let birthday = Rule::parse("RRULE:FREQ=YEARLY").unwrap();
        assert_eq!(birthday.occurrences(d(1951, 12, 30), d(2026, 12, 1), d(2027, 1, 31)), [d(2026, 12, 30)]);
    }

    #[test]
    fn days_in_other_zones() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let ny = Place::of(Some("America/New_York"));
        // the end of December 20 there is 6 hours before Israel's midnight... in UTC it's the 21st
        let r = Rule::parse_in("RRULE:FREQ=DAILY;UNTIL=20261221T045900Z", &ny).unwrap();
        assert_eq!(r.end, End::Until(d(12, 20)));
        assert_eq!(r.to_rrule_in(false, &ny), "RRULE:FREQ=DAILY;UNTIL=20261221T045900Z");
        assert_eq!(truncate(&["RRULE:FREQ=DAILY;COUNT=9".into()], d(12, 21), false, &ny), ["RRULE:FREQ=DAILY;UNTIL=20261221T045900Z"]);
        // days that are left out go along
        let next = |x: NaiveDate| x + Duration::days(1);
        let at = NaiveTime::from_hms_opt(20, 0, 0).map(|t| (t, &ny));
        assert_eq!(dates_of("EXDATE;TZID=America/New_York:20261214T200000,20261221T200000", &ny), [d(12, 14), d(12, 21)]);
        assert_eq!(dates_of("EXDATE:20261215T010000Z", &ny), [d(12, 14)]);
        assert_eq!(dates_of("EXDATE;TZID=\"(UTC+02:00) Jerusalem\":20261214T200000", &ny), [d(12, 14)]);
        assert_eq!(redate("EXDATE;TZID=America/New_York:20261214T200000", &ny, at, next), "EXDATE:20261216T010000Z");
        assert_eq!(redate("EXDATE;VALUE=DATE:20261214,20261221", &Place::Here, None, next), "EXDATE;VALUE=DATE:20261215,20261222");
        assert_eq!(redate("EXDATE", &Place::Here, None, next), "EXDATE");
    }

    #[test]
    fn the_rest_of_a_series() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let rest = |rule: &str, start, from| rest_of(&[format!("RRULE:{rule}")], start, from)[0]["RRULE:".len()..].to_string();
        // Mon 7, Wed 9, Mon 14, Wed 16...
        assert_eq!(rest("FREQ=WEEKLY;WKST=SU;COUNT=5;BYDAY=MO,WE", d(12, 7), d(12, 14)), "FREQ=WEEKLY;WKST=SU;COUNT=3;BYDAY=MO,WE");
        assert_eq!(rest("FREQ=WEEKLY;INTERVAL=2;COUNT=4", d(9, 1), d(9, 29)), "FREQ=WEEKLY;INTERVAL=2;COUNT=2");
        assert_eq!(rest("FREQ=MONTHLY;COUNT=12;BYDAY=2TU", d(1, 13), d(3, 10)), "FREQ=MONTHLY;COUNT=10;BYDAY=2TU");
        assert_eq!(rest("FREQ=MONTHLY;COUNT=3;BYDAY=-1FR", d(1, 30), d(3, 27)), "FREQ=MONTHLY;COUNT=1;BYDAY=-1FR");
        // both parts together are the whole series
        let whole = Rule::parse("RRULE:FREQ=MONTHLY;BYMONTHDAY=31;COUNT=6").unwrap();
        let all = whole.occurrences(d(1, 31), d(1, 1), d(12, 31));
        assert_eq!(all.len(), 6);
        for from in &all[1..] {
            let lines = [whole.to_rrule(true)];
            let first = Rule::parse(&truncate(&lines, *from, true, &Place::Here)[0]).unwrap().occurrences(d(1, 31), d(1, 1), d(12, 31));
            let rest = Rule::parse(&rest_of(&lines, d(1, 31), *from)[0]).unwrap().occurrences(*from, d(1, 1), d(12, 31));
            assert_eq!([first, rest].concat(), all);
        }
        // nothing to count
        assert_eq!(rest("FREQ=DAILY;UNTIL=20261220T215900Z", d(12, 7), d(12, 9)), "FREQ=DAILY;UNTIL=20261220T215900Z");
        assert_eq!(rest("FREQ=DAILY", d(12, 7), d(12, 9)), "FREQ=DAILY");
        // not something we can count
        assert_eq!(rest("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=5", d(1, 30), d(3, 31)), "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1");
    }
}
