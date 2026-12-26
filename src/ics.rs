//! Reading .ics (iCalendar) files for Settings → Import, like Google Calendar's import: the
//! events in the file are added to one of your calendars.

use crate::model::local_at;
use crate::tz;
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub enum IcsTime {
    Date(NaiveDate),
    Utc(DateTime<Utc>),
    /// Wall clock time in a time zone, by its usual name (Europe/London).
    Zoned(NaiveDateTime, String),
    /// No zone given (or one nobody knows): this PC's time.
    Floating(NaiveDateTime),
}

#[derive(Clone, Debug)]
pub struct Item {
    /// The same wherever this event is. (Made from what's in it if the file doesn't say.)
    pub uid: String,
    pub title: String,
    pub description: String,
    pub location: String,
    pub start: IcsTime,
    pub end: IcsTime,
    pub transparent: bool,
    pub private: bool,
    /// RRULE / EXDATE / RDATE lines, as Google takes them.
    pub recurrence: Vec<String>,
    /// When someone changed it last.
    pub modified: Option<DateTime<Utc>>,
    /// Occurrences that aren't like the others: when each would have been, and what it is now
    /// (None: it was cancelled).
    pub changed: Vec<(IcsTime, Option<Item>)>,
}

pub struct Parsed {
    pub items: Vec<Item>,
    /// Cancelled events, which aren't imported.
    pub skipped: usize,
}

/// A line of the file: `NAME;PARAMETER=value:VALUE`.
#[derive(Clone)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn read(line: &str) -> Option<Prop> {
        // (in quotes there can be anything: TZID="(UTC+02:00) Jerusalem")
        let (mut quoted, mut cuts, mut colon) = (false, vec![], None);
        for (i, c) in line.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' if !quoted => cuts.push(i),
                ':' if !quoted => {
                    colon = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let colon = colon.or_else(|| line.find(':'))?;
        cuts.retain(|i| *i < colon);
        cuts.push(colon);
        let name = line[..cuts[0]].trim().to_ascii_uppercase();
        let params = cuts.windows(2).filter_map(|w| line[w[0] + 1..w[1]].split_once('='));
        Some(Prop { name, params: params.map(|(k, v)| (k.to_ascii_uppercase(), v.trim_matches('"').to_string())).collect(), value: line[colon + 1..].to_string() })
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn is(&self, value: &str) -> bool {
        self.value.trim().eq_ignore_ascii_case(value)
    }

    fn time(&self) -> Option<IcsTime> {
        self.time_of(&self.value)
    }

    fn time_of(&self, v: &str) -> Option<IcsTime> {
        let v = v.trim();
        if self.param("VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE")) || v.len() == 8 {
            return NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok().map(IcsTime::Date);
        }
        let (body, utc) = match v.strip_suffix(['Z', 'z']) {
            Some(b) => (b, true),
            None => (v, false),
        };
        let t = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S").or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M")).ok()?;
        Some(match self.param("TZID").and_then(tz::usual_name) {
            _ if utc => IcsTime::Utc(Utc.from_utc_datetime(&t)),
            Some(z) => IcsTime::Zoned(t, z),
            None => IcsTime::Floating(t),
        })
    }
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
    out.trim().to_string()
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
                let unit = match (c, in_time) {
                    ('W', _) => 7 * 86400,
                    ('D', _) => 86400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                total = total.checked_add(n.checked_mul(unit)?)?;
            }
        }
    }
    Duration::try_seconds(if neg { -total } else { total })
}

/// Reads a file. (As bytes: a long line can be broken in the middle of a letter.)
pub fn parse(file: &[u8]) -> Parsed {
    let mut lines: Vec<Vec<u8>> = vec![];
    for raw in file.split(|b| *b == b'\n') {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        match raw {
            [b' ' | b'\t', more @ ..] if !lines.is_empty() => lines.last_mut().unwrap().extend(more),
            _ => lines.push(raw.to_vec()),
        }
    }
    let mut events: Vec<Vec<Prop>> = vec![];
    let mut cur: Option<Vec<Prop>> = None;
    let mut depth = 0; // blocks inside the event (alarms)
    for line in &lines {
        let line = String::from_utf8_lossy(line);
        let Some(p) = Prop::read(line.trim_start_matches('\u{feff}')) else { continue };
        match p.name.as_str() {
            "BEGIN" if p.is("VEVENT") => (cur, depth) = (Some(vec![]), 0),
            "END" if p.is("VEVENT") => events.extend(cur.take()),
            "BEGIN" => depth += 1,
            "END" => depth -= 1,
            _ => cur.iter_mut().filter(|_| depth == 0).for_each(|c| c.push(p.clone())),
        }
    }

    let mut out = Parsed { items: vec![], skipped: 0 };
    let mut single = vec![];
    for props in &events {
        let get = |n: &str| props.iter().find(|p| p.name == n);
        let cancelled = get("STATUS").is_some_and(|p| p.is("CANCELLED"));
        let item = build(props);
        match (get("RECURRENCE-ID").and_then(Prop::time), item) {
            (Some(at), Some(item)) => single.push((item.uid.clone(), at, Some(item).filter(|_| !cancelled))),
            (Some(at), None) if cancelled => single.extend(get("UID").map(|u| (u.value.trim().to_string(), at, None))),
            (None, Some(item)) if !cancelled => out.items.push(item),
            _ => out.skipped += 1,
        }
    }
    for (uid, at, item) in single {
        match (out.items.iter_mut().find(|x| x.uid == uid && !x.recurrence.is_empty()), item) {
            (Some(series), item) => {
                let at = at.like(&series.start);
                series.changed.push((at, item));
            }
            // just one of a series: an event like any other
            (None, Some(item)) => out.items.push(Item { uid: format!("{uid}-{}", at.stamp()), recurrence: vec![], ..item }),
            (None, None) => out.skipped += 1,
        }
    }
    out
}

fn build(props: &[Prop]) -> Option<Item> {
    let get = |n: &str| props.iter().find(|p| p.name == n);
    let text = |n: &str| get(n).map(|p| unescape(&p.value)).unwrap_or_default();
    let mut start = get("DTSTART")?.time()?;
    let mut end = get("DTEND").and_then(Prop::time);
    if end.is_none() {
        end = get("DURATION").and_then(|p| parse_duration(&p.value)).map(|d| start.after(d));
    }
    // (Outlook: from one midnight to another)
    let midnight = |t: &IcsTime| match t {
        IcsTime::Zoned(t, _) | IcsTime::Floating(t) if t.time() == NaiveTime::MIN => Some(IcsTime::Date(t.date())),
        _ => None,
    };
    if get("X-MICROSOFT-CDO-ALLDAYEVENT").is_some_and(|p| p.is("TRUE")) {
        if let (Some(a), Some(b)) = (midnight(&start), end.as_ref().and_then(midnight)) {
            (start, end) = (a, Some(b));
        }
    }
    let end = end.filter(|e| match (&start, e) {
        (IcsTime::Date(a), IcsTime::Date(b)) => a < b,
        (IcsTime::Date(_), _) | (_, IcsTime::Date(_)) => false,
        _ => start.utc() <= e.utc(),
    });
    let end = end.unwrap_or_else(|| match &start {
        IcsTime::Date(d) => IcsTime::Date(*d + Duration::days(1)),
        t => t.clone(),
    });

    let mut recurrence = vec![];
    for p in props {
        match p.name.as_str() {
            "RRULE" | "EXRULE" => recurrence.push(format!("{}:{}", p.name, rule(p.value.trim(), &start))),
            "EXDATE" | "RDATE" => {
                // (or periods, from a time to another)
                let days = p.value.split(',').filter_map(|v| p.time_of(v.split('/').next()?));
                recurrence.extend(days.map(|t| format!("{}{}", p.name, t.like(&start).value())));
            }
            _ => {}
        }
    }
    if !recurrence.iter().any(|l| l.starts_with("RRULE") || l.starts_with("RDATE")) {
        recurrence.clear();
    }

    let mut description = text("DESCRIPTION");
    let url = get("URL").map(|p| p.value.trim()).filter(|u| u.starts_with("http") && !description.contains(u));
    if let Some(u) = url {
        description = if description.is_empty() { u.into() } else { format!("{description}\n\n{u}") };
    }
    let (title, location) = (text("SUMMARY"), text("LOCATION"));
    let uid = get("UID").map(|p| p.value.trim().to_string()).filter(|u| !u.is_empty());
    let uid = uid.unwrap_or_else(|| format!("{:016x}@calendar-rs", hash(&format!("{title}\n{location}\n{start:?}\n{end:?}\n{recurrence:?}"))));
    Some(Item {
        uid,
        title,
        description,
        location,
        start,
        end,
        transparent: get("TRANSP").is_some_and(|p| p.is("TRANSPARENT")),
        private: get("CLASS").is_some_and(|p| p.is("PRIVATE") || p.is("CONFIDENTIAL")),
        recurrence,
        modified: get("LAST-MODIFIED").and_then(Prop::time).map(|t| t.utc()),
        changed: vec![],
    })
}

/// A rule, with the day it ends on the way Google wants it: a day for all-day events, otherwise
/// a moment.
fn rule(rule: &str, start: &IcsTime) -> String {
    let until = |v: &str| {
        let zone = match start {
            IcsTime::Zoned(_, z) => vec![("TZID".to_string(), z.clone())],
            _ => vec![],
        };
        let p = Prop { name: String::new(), params: zone, value: v.into() };
        Some(match (start, p.time()?) {
            (IcsTime::Date(_), IcsTime::Date(d)) => d.format("%Y%m%d").to_string(),
            (IcsTime::Date(_), t) => t.local().format("%Y%m%d").to_string(),
            // (with everything on that day)
            (_, IcsTime::Date(d)) => start.on(d, NaiveTime::from_hms_opt(23, 59, 59)?).stamp(),
            (_, t) => t.stamp(),
        })
    };
    let part = |p: &str| p.strip_prefix("UNTIL=").and_then(until).map_or_else(|| p.to_string(), |u| format!("UNTIL={u}"));
    rule.split(';').filter(|p| !p.is_empty()).map(part).collect::<Vec<_>>().join(";")
}

/// (FNV-1a: it's the same on every PC and in every version.)
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

impl IcsTime {
    pub fn utc(&self) -> DateTime<Utc> {
        match self {
            IcsTime::Utc(t) => *t,
            IcsTime::Zoned(t, z) => match tz::find_iana(z) {
                Some(zone) => zone.moment(*t),
                None => IcsTime::Floating(*t).utc(),
            },
            IcsTime::Date(d) => local_at(*d, 0).to_utc(),
            IcsTime::Floating(t) => Local.from_local_datetime(t).earliest().unwrap_or_else(|| local_at(t.date(), 0)).to_utc(),
        }
    }

    pub fn local(&self) -> DateTime<Local> {
        self.utc().with_timezone(&Local)
    }

    fn after(&self, d: Duration) -> IcsTime {
        match self {
            IcsTime::Date(x) => IcsTime::Date(*x + Duration::days(d.num_days())),
            IcsTime::Utc(x) => IcsTime::Utc(*x + d),
            IcsTime::Zoned(x, z) => IcsTime::Zoned(*x + d, z.clone()),
            IcsTime::Floating(x) => IcsTime::Floating(*x + d),
        }
    }

    /// That time of day, on the clock this one is on.
    fn on(&self, d: NaiveDate, t: NaiveTime) -> IcsTime {
        match self {
            IcsTime::Date(_) => IcsTime::Date(d),
            IcsTime::Utc(_) => IcsTime::Utc(d.and_time(t).and_utc()),
            IcsTime::Zoned(_, z) => IcsTime::Zoned(d.and_time(t), z.clone()),
            IcsTime::Floating(_) => IcsTime::Floating(d.and_time(t)),
        }
    }

    /// One occurrence of a series that begins at `start`. Some files only have the day, or have a
    /// time for all-day events.
    fn like(self, start: &IcsTime) -> IcsTime {
        match (&self, start) {
            (IcsTime::Date(d), IcsTime::Zoned(t, _) | IcsTime::Floating(t)) => start.on(*d, t.time()),
            (IcsTime::Date(d), IcsTime::Utc(t)) => start.on(*d, t.time()),
            (IcsTime::Zoned(t, _) | IcsTime::Floating(t), IcsTime::Date(_)) => IcsTime::Date(t.date()),
            (IcsTime::Utc(t), IcsTime::Date(_)) => IcsTime::Date(t.date_naive()),
            _ => self,
        }
    }

    /// The way it is at the end of the ids Google gives to occurrences.
    pub fn stamp(&self) -> String {
        match self {
            IcsTime::Date(d) => d.format("%Y%m%d").to_string(),
            t => t.utc().format("%Y%m%dT%H%M%SZ").to_string(),
        }
    }

    /// For a line of its own, from after the name.
    fn value(&self) -> String {
        match self {
            IcsTime::Date(_) => format!(";VALUE=DATE:{}", self.stamp()),
            IcsTime::Zoned(t, z) => format!(";TZID={z}:{}", t.format("%Y%m%dT%H%M%S")),
            _ => format!(":{}", self.stamp()),
        }
    }

    /// Google's start/end JSON. `tz` (the calendar's) is needed by events that repeat.
    fn json(&self, tz: Option<&str>) -> Value {
        match self {
            IcsTime::Date(d) => json!({ "date": d.format("%Y-%m-%d").to_string() }),
            IcsTime::Zoned(t, z) => json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": z }),
            IcsTime::Utc(t) if tz.is_some() => json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%SZ").to_string(), "timeZone": "UTC" }),
            _ => {
                let mut v = json!({ "dateTime": self.local().to_rfc3339() });
                if let Some(tz) = tz {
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

    /// The event the way Google has it (`cal_tz`: the time zone of the calendar it goes to).
    pub fn body(&self, cal_tz: Option<&str>) -> Value {
        let tz = if self.recurrence.is_empty() { None } else { Some(cal_tz.unwrap_or("UTC")) };
        let mut b = json!({
            "summary": self.title,
            "description": self.description,
            "location": self.location,
            "start": self.start.json(tz),
            "end": self.end.json(tz),
            "transparency": if self.transparent { "transparent" } else { "opaque" },
        });
        if self.private {
            b["visibility"] = json!("private");
        }
        if !self.recurrence.is_empty() {
            b["recurrence"] = json!(self.recurrence);
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Team lunch\\, Friday\r\nDTSTART:20270108T110000Z\r\nDTEND:20270108T120000Z\r\nLOCATION:Cafe\r\nDESCRIPTION:Line one\\nline t\r\n wo\r\nBEGIN:VALARM\r\nTRIGGER:-PT10M\r\nDESCRIPTION:alarm\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20270101\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:gym\r\nSUMMARY:Gym\r\nDTSTART;TZID=America/New_York:20270104T070000\r\nDURATION:PT1H30M\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE\r\nEXDATE;TZID=America/New_York:20270106T070000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:gym\r\nSUMMARY:Gym (later)\r\nRECURRENCE-ID;TZID=America/New_York:20270111T070000\r\nDTSTART:20270111T140000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:gone\r\nSUMMARY:Gone\r\nSTATUS:CANCELLED\r\nDTSTART:20270111T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn event(lines: &str) -> Item {
        let p = parse(format!("BEGIN:VEVENT\n{lines}\nEND:VEVENT\n").as_bytes());
        assert_eq!((p.items.len(), p.skipped), (1, 0), "{lines}");
        p.items[0].clone()
    }

    #[test]
    fn reads_events() {
        let p = parse(SAMPLE.as_bytes());
        assert_eq!((p.items.len(), p.skipped), (3, 1));
        let a = &p.items[0];
        assert_eq!((a.uid.as_str(), a.title.as_str(), a.location.as_str()), ("1", "Team lunch, Friday", "Cafe"));
        assert_eq!(a.description, "Line one\nline two");
        let b = &p.items[1];
        assert!(b.all_day() && b.uid.ends_with("@calendar-rs"));
        assert_eq!(b.end, IcsTime::Date(day(2027, 1, 2)));
        assert_eq!(parse(SAMPLE.as_bytes()).items[1].uid, b.uid, "the same every time");
        let c = &p.items[2];
        assert_eq!(c.recurrence, ["RRULE:FREQ=WEEKLY;BYDAY=MO,WE", "EXDATE;TZID=America/New_York:20270106T070000"]);
        let body = c.body(Some("Asia/Jerusalem"));
        assert_eq!(body["start"]["timeZone"], "America/New_York");
        assert_eq!(body["end"]["dateTime"], "2027-01-04T08:30:00");
        // the one that was moved
        let [(at, Some(moved))] = &c.changed[..] else { panic!("{:?}", c.changed) };
        assert_eq!((at.stamp().as_str(), moved.title.as_str()), ("20270111T120000Z", "Gym (later)"));
        assert_eq!(moved.start.stamp(), "20270111T140000Z");
    }

    #[test]
    fn reads_what_other_programs_write() {
        // Outlook: its own names for time zones, in quotes, and "all day" as a time
        for zone in ["Israel Standard Time", "\"(UTC+02:00) Jerusalem\"", "/mozilla.org/20050126_1/Asia/Jerusalem", "Asia/Jerusalem"] {
            let e = event(&format!("DTSTART;TZID={zone}:20270104T090000\nDTEND;TZID={zone}:20270104T100000"));
            let IcsTime::Zoned(_, z) = &e.start else { panic!("{zone}: {:?}", e.start) };
            assert!(z == "Asia/Jerusalem" && e.start.stamp() == "20270104T070000Z", "{zone}: {z}");
        }
        let e = event("X-MICROSOFT-CDO-ALLDAYEVENT:TRUE\nDTSTART;TZID=Israel Standard Time:20270104T000000\nDTEND;TZID=Israel Standard Time:20270106T000000");
        assert_eq!((e.start, e.end), (IcsTime::Date(day(2027, 1, 4)), IcsTime::Date(day(2027, 1, 6))));
        // a zone nobody knows is this PC's; nonsense is left out
        assert!(matches!(event("DTSTART;TZID=Mars/Olympus:20270104T090000").start, IcsTime::Floating(_)));
        for bad in ["DTSTART:tomorrow", "DTSTART;VALUE=DATE:2027אא", "DTSTART;VALUE=DATE:1", "DTSTART", "SUMMARY:No time"] {
            let p = parse(format!("BEGIN:VEVENT\n{bad}\nEND:VEVENT").as_bytes());
            assert_eq!((p.items.len(), p.skipped), (0, 1), "{bad}");
        }
        // ends that can't be
        assert_eq!(event("DTSTART;VALUE=DATE:20270104\nDTEND;VALUE=DATE:20270104").end, IcsTime::Date(day(2027, 1, 5)));
        assert_eq!(event("DTSTART:20270104T090000Z\nDTEND:20270104T080000Z").end.stamp(), "20270104T090000Z");
        assert_eq!(event("DTSTART:20270104T090000Z\nDTEND;VALUE=DATE:20270105").end.stamp(), "20270104T090000Z");
        // a line that breaks off in the middle of a letter
        let mut file = "BEGIN:VEVENT\r\nDTSTART:20270104T090000Z\r\nSUMMARY:שלום".as_bytes().to_vec();
        file.insert(file.len() - 3, b' ');
        file.splice(file.len() - 4..file.len() - 4, *b"\r\n");
        file.extend(b"\r\nEND:VEVENT");
        assert_eq!(parse(&file).items[0].title, "שלום");
        // links, and private ones
        assert_eq!(event("DTSTART:20270104T090000Z\nDESCRIPTION:Come\nURL:https://example.com/x").description, "Come\n\nhttps://example.com/x");
        assert_eq!(event("DTSTART:20270104T090000Z\nCLASS:PRIVATE").body(None)["visibility"], "private");
    }

    #[test]
    fn series_the_way_google_takes_them() {
        let lines = |l: &str| event(l).recurrence;
        // until: a moment, or a day for all-day events
        assert_eq!(lines("DTSTART;TZID=Asia/Jerusalem:20270104T090000\nRRULE:FREQ=DAILY;UNTIL=20270110"), ["RRULE:FREQ=DAILY;UNTIL=20270110T215959Z"]);
        assert_eq!(lines("DTSTART;TZID=Asia/Jerusalem:20270104T090000\nRRULE:FREQ=DAILY;UNTIL=20270110T090000;INTERVAL=2"), ["RRULE:FREQ=DAILY;UNTIL=20270110T070000Z;INTERVAL=2"]);
        assert_eq!(lines("DTSTART;VALUE=DATE:20270104\nRRULE:FREQ=DAILY;UNTIL=20270110"), ["RRULE:FREQ=DAILY;UNTIL=20270110"]);
        // days that are left out: with the time, whatever the file has
        let e = lines("DTSTART;TZID=Asia/Jerusalem:20270104T090000\nRRULE:FREQ=DAILY\nEXDATE;VALUE=DATE:20270105,20270106\nEXDATE:20270107T070000Z");
        assert_eq!(e[1..], ["EXDATE;TZID=Asia/Jerusalem:20270105T090000", "EXDATE;TZID=Asia/Jerusalem:20270106T090000", "EXDATE:20270107T070000Z"]);
        assert_eq!(lines("DTSTART;VALUE=DATE:20270104\nRRULE:FREQ=DAILY\nEXDATE:20270105T000000")[1], "EXDATE;VALUE=DATE:20270105");
        // (without a rule there's nothing to leave out)
        assert!(lines("DTSTART;VALUE=DATE:20270104\nEXDATE;VALUE=DATE:20270105").is_empty());
        // one of a series on its own, and one that was cancelled
        let one = event("UID:x\nRECURRENCE-ID:20270105T090000Z\nDTSTART:20270105T100000Z");
        assert_eq!(one.uid, "x-20270105T090000Z");
        let p = parse(b"BEGIN:VEVENT\nUID:x\nRECURRENCE-ID;VALUE=DATE:20270105\nDTSTART:20270105T100000Z\nSTATUS:CANCELLED\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nDTSTART:20270104T090000Z\nRRULE:FREQ=DAILY\nEND:VEVENT");
        assert!(matches!(&p.items[0].changed[..], [(at, None)] if at.stamp() == "20270105T090000Z"));
        // a series in UTC stays in UTC
        assert_eq!(p.items[0].body(Some("Asia/Jerusalem"))["start"], json!({ "dateTime": "2027-01-04T09:00:00Z", "timeZone": "UTC" }));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT1H30M"), Some(Duration::minutes(90)));
        assert_eq!(parse_duration("P2D"), Some(Duration::days(2)));
        assert_eq!(parse_duration("P1W"), Some(Duration::days(7)));
        assert_eq!(parse_duration("P99999999999999999W"), None);
    }
}
