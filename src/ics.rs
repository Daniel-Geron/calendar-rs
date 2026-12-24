//! Reading .ics (iCalendar) files for Settings → Import, like Google Calendar's import: the
//! events in the file are added to one of your calendars.

use crate::model::{Event, local_at};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub enum IcsTime {
    Date(NaiveDate),
    Utc(DateTime<Utc>),
    /// Wall clock time in a named zone (an IANA name like Europe/London, or a Windows one).
    Zoned(NaiveDateTime, String),
    /// No zone given: this PC's time.
    Floating(NaiveDateTime),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub title: String,
    pub description: String,
    pub location: String,
    pub start: IcsTime,
    pub end: IcsTime,
    pub transparent: bool,
    /// RRULE / EXDATE / RDATE lines, as Google takes them.
    pub recurrence: Vec<String>,
}

pub struct Parsed {
    pub items: Vec<Item>,
    /// Cancelled events and changed single occurrences of a series, which aren't imported.
    pub skipped: usize,
}

fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params.iter().find(|(k, _)| k == name).map(|(_, v)| v.trim_matches('"'))
}

fn parse_time(value: &str, params: &[(String, String)]) -> Option<IcsTime> {
    let v = value.trim();
    if param(params, "VALUE") == Some("DATE") || v.len() == 8 {
        return NaiveDate::parse_from_str(&v[..8.min(v.len())], "%Y%m%d").ok().map(IcsTime::Date);
    }
    let (body, utc) = match v.strip_suffix('Z') {
        Some(b) => (b, true),
        None => (v, false),
    };
    let t = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S").ok()?;
    Some(if utc {
        IcsTime::Utc(Utc.from_utc_datetime(&t))
    } else if let Some(z) = param(params, "TZID") {
        IcsTime::Zoned(t, z.trim_start_matches('/').to_string())
    } else {
        IcsTime::Floating(t)
    })
}

/// ISO 8601 durations as iCalendar uses them: P1D, PT1H30M, P1W...
fn parse_duration(v: &str) -> Option<Duration> {
    let v = v.trim();
    let (neg, v) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v.trim_start_matches('+')),
    };
    let v = v.strip_prefix('P')?;
    let (mut total, mut num, mut in_time) = (0i64, String::new(), false);
    for c in v.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            _ => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                total += n * match (c, in_time) {
                    ('W', _) => 7 * 86400,
                    ('D', _) => 86400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    Some(Duration::seconds(if neg { -total } else { total }))
}

fn shift(t: &IcsTime, d: Duration) -> IcsTime {
    match t {
        IcsTime::Date(x) => IcsTime::Date(*x + Duration::days(d.num_days().max(1))),
        IcsTime::Utc(x) => IcsTime::Utc(*x + d),
        IcsTime::Zoned(x, z) => IcsTime::Zoned(*x + d, z.clone()),
        IcsTime::Floating(x) => IcsTime::Floating(*x + d),
    }
}

pub fn parse(text: &str) -> Parsed {
    // unfold continued lines
    let mut lines: Vec<String> = vec![];
    for raw in text.lines() {
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&raw[1..]);
        } else {
            lines.push(raw.to_string());
        }
    }
    let mut out = Parsed { items: vec![], skipped: 0 };
    let mut cur: Option<Vec<(String, Vec<(String, String)>, String)>> = None;
    let mut depth = 0; // nested blocks inside the event (alarms)
    for line in lines {
        let Some((head, value)) = line.split_once(':') else { continue };
        let mut parts = head.split(';');
        let name = parts.next().unwrap_or_default().to_ascii_uppercase();
        let params: Vec<(String, String)> = parts.filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_ascii_uppercase(), v.to_string())).collect();
        match (name.as_str(), value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VEVENT") => {
                cur = Some(vec![]);
                depth = 0;
            }
            ("BEGIN", _) if cur.is_some() => depth += 1,
            ("END", "VEVENT") => {
                if let Some(props) = cur.take() {
                    match build(&props, head_lines(&props)) {
                        Some(i) => out.items.push(i),
                        None => out.skipped += 1,
                    }
                }
            }
            ("END", _) if cur.is_some() => depth -= 1,
            _ => {
                if let Some(props) = cur.as_mut().filter(|_| depth == 0) {
                    props.push((name, params, value.to_string()));
                }
            }
        }
    }
    out
}

/// The original "NAME;PARAMS:value" lines of the recurrence properties.
fn head_lines(props: &[(String, Vec<(String, String)>, String)]) -> Vec<String> {
    props
        .iter()
        .filter(|(n, _, _)| matches!(n.as_str(), "RRULE" | "EXDATE" | "RDATE"))
        .map(|(n, ps, v)| {
            let ps: String = ps.iter().map(|(k, v)| format!(";{k}={v}")).collect();
            format!("{n}{ps}:{v}")
        })
        .collect()
}

fn build(props: &[(String, Vec<(String, String)>, String)], recurrence: Vec<String>) -> Option<Item> {
    let get = |n: &str| props.iter().find(|(k, _, _)| k == n);
    if get("RECURRENCE-ID").is_some() || get("STATUS").is_some_and(|(_, _, v)| v.trim().eq_ignore_ascii_case("CANCELLED")) {
        return None;
    }
    let (_, sp, sv) = get("DTSTART")?;
    let start = parse_time(sv, sp)?;
    let end = match get("DTEND").and_then(|(_, p, v)| parse_time(v, p)) {
        Some(e) => e,
        None => match get("DURATION").and_then(|(_, _, v)| parse_duration(v)) {
            Some(d) => shift(&start, d),
            None => match start {
                IcsTime::Date(_) => shift(&start, Duration::days(1)),
                _ => start.clone(),
            },
        },
    };
    let text = |n: &str| get(n).map(|(_, _, v)| unescape(v)).unwrap_or_default();
    Some(Item {
        title: text("SUMMARY"),
        description: text("DESCRIPTION"),
        location: text("LOCATION"),
        start,
        end,
        transparent: get("TRANSP").is_some_and(|(_, _, v)| v.trim().eq_ignore_ascii_case("TRANSPARENT")),
        recurrence,
    })
}

impl IcsTime {
    /// This PC's time for the moment (zones Windows doesn't know by that name count as local).
    pub fn local(&self) -> DateTime<Local> {
        match self {
            IcsTime::Date(d) => local_at(*d, 0),
            IcsTime::Utc(t) => t.with_timezone(&Local),
            IcsTime::Zoned(t, z) => match crate::tz::find(z) {
                Some(zone) => {
                    // the UTC time whose wall clock in the zone is `t` (one correction for DST)
                    let guess = Utc.from_utc_datetime(t);
                    let first = guess - Duration::minutes(zone.offset_at(guess));
                    (guess - Duration::minutes(zone.offset_at(first))).with_timezone(&Local)
                }
                None => Local.from_local_datetime(t).earliest().unwrap_or_else(Local::now),
            },
            IcsTime::Floating(t) => Local.from_local_datetime(t).earliest().unwrap_or_else(Local::now),
        }
    }

    /// Google's start/end JSON. `fallback_tz` (the calendar's) is needed by repeating events.
    fn json(&self, fallback_tz: Option<&str>) -> Value {
        match self {
            IcsTime::Date(d) => json!({ "date": d.format("%Y-%m-%d").to_string() }),
            IcsTime::Zoned(t, z) if z.contains('/') => json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": z }),
            _ => {
                let mut v = json!({ "dateTime": self.local().to_rfc3339() });
                if let Some(tz) = fallback_tz {
                    v["timeZone"] = json!(tz);
                }
                v
            }
        }
    }
}

impl Item {
    pub fn all_day(&self) -> bool {
        matches!(self.start, IcsTime::Date(_))
    }

    /// The body for Google's events.insert.
    pub fn body(&self, cal_tz: Option<&str>) -> Value {
        let tz = if self.recurrence.is_empty() { None } else { cal_tz };
        let mut b = json!({
            "summary": self.title,
            "description": self.description,
            "location": self.location,
            "start": self.start.json(tz),
            "end": self.end.json(tz),
            "transparency": if self.transparent { "transparent" } else { "opaque" },
        });
        if !self.recurrence.is_empty() {
            b["recurrence"] = json!(self.recurrence);
        }
        b
    }

    /// As an event for the demo, which keeps changes on this PC.
    pub fn event(&self, cal_id: &str, n: usize) -> Event {
        Event {
            id: format!("import{n}"),
            cal_id: cal_id.to_string(),
            title: self.title.clone(),
            description: self.description.clone(),
            location: self.location.clone(),
            all_day: self.all_day(),
            start: self.start.local(),
            end: self.end.local(),
            transparent: self.transparent,
            visibility: "default".into(),
            use_default_reminders: true,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Team lunch\\, Friday\r\nDTSTART:20270108T110000Z\r\nDTEND:20270108T120000Z\r\nLOCATION:Cafe\r\nDESCRIPTION:Line one\\nline t\r\n wo\r\nBEGIN:VALARM\r\nTRIGGER:-PT10M\r\nDESCRIPTION:alarm\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20270101\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Gym\r\nDTSTART;TZID=America/New_York:20270104T070000\r\nDURATION:PT1H30M\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE\r\nEXDATE;TZID=America/New_York:20270106T070000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Moved\r\nRECURRENCE-ID:20270111T070000Z\r\nDTSTART:20270111T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn reads_events() {
        let p = parse(SAMPLE);
        assert_eq!(p.items.len(), 3);
        assert_eq!(p.skipped, 1);
        let a = &p.items[0];
        assert_eq!(a.title, "Team lunch, Friday");
        assert_eq!(a.description, "Line one\nline two");
        assert_eq!(a.location, "Cafe");
        let b = &p.items[1];
        assert!(b.all_day());
        assert_eq!(b.end, IcsTime::Date(NaiveDate::from_ymd_opt(2027, 1, 2).unwrap()));
        let c = &p.items[2];
        assert_eq!(c.recurrence, vec!["RRULE:FREQ=WEEKLY;BYDAY=MO,WE", "EXDATE;TZID=America/New_York:20270106T070000"]);
        let body = c.body(Some("Asia/Jerusalem"));
        assert_eq!(body["start"]["timeZone"], "America/New_York");
        assert_eq!(body["end"]["dateTime"], "2027-01-04T08:30:00");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT1H30M"), Some(Duration::minutes(90)));
        assert_eq!(parse_duration("P2D"), Some(Duration::days(2)));
        assert_eq!(parse_duration("P1W"), Some(Duration::days(7)));
    }
}
