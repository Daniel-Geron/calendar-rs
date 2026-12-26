//! Tests of the way to Google and back: the app talks over HTTP with a pretend Google on this PC
//! just as it does with the real one, also when the connection is bad. (Events there are those of
//! `edittest.rs`; calendars, tasks, files and the sign-in are here.)

use crate::api::{Api, parse_event, status_of};
use crate::app::{AuthState, Modal};
use crate::auth::{dec, enc};
use crate::birthdays::{self, BIRTHDAYS_CAL};
use crate::calendars::CalChange;
use crate::config::{ClientCreds, View};
use crate::edits::{Google as _, occurrences};
use crate::editor::master_lines;
use crate::edittest::{Dice, ME, Pretend, gone, key, seeds, single, some_events, whole};
use crate::model::*;
use crate::tasks::{GTask, TASKS_CAL};
use crate::uitest::Rig;
use crate::viewtest::anything;
use base64::Engine;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use egui::{Key, pos2, vec2};
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration as StdDuration, Instant};

// ---------------------------------------------------------------------------
// Where it is

/// An address there, in the place of a real one.
pub struct At(&'static str);

impl std::fmt::Display for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "http://127.0.0.1:{}{}", port(), self.0)
    }
}

pub const BASE: At = At("/calendar/v3");
pub const TASKS: At = At("/tasks/v1");
pub const UPLOAD: At = At("/upload");
pub const AUTH_URL: At = At("/auth");
pub const TOKEN_URL: At = At("/token");
pub const REVOKE_URL: At = At("/revoke");

/// Those who have an account there.
static PEOPLE: Mutex<BTreeMap<String, Arc<Account>>> = Mutex::new(BTreeMap::new());

fn port() -> u16 {
    static PORT: OnceLock<u16> = OnceLock::new();
    *PORT.get_or_init(|| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || l.incoming().flatten().for_each(|s| _ = std::thread::spawn(move || serve(s))));
        port
    })
}

/// Opens a page there, like a browser: goes where it's sent.
pub fn browse(url: &str) -> bool {
    let mine = url.starts_with(&AUTH_URL.to_string());
    if mine {
        let url = url.to_string();
        std::thread::spawn(move || _ = crate::auth::agent().get(&url).call());
    }
    mine
}

// ---------------------------------------------------------------------------
// HTTP

struct Request {
    method: String,
    path: Vec<String>,
    query: HashMap<String, String>,
    /// The access token.
    token: String,
    body: Vec<u8>,
}

enum Answer {
    Is(Value),
    /// Look there.
    Go(u16, String),
    Not(u16, String),
    /// The connection breaks off.
    Nothing,
}

use Answer::{Go, Is, Not, Nothing};

fn pairs(s: &str) -> HashMap<String, String> {
    s.split('&').filter_map(|x| x.split_once('=')).map(|(k, v)| (dec(k), dec(v))).collect()
}

impl Request {
    /// The next one on this connection.
    fn read(r: &mut impl BufRead) -> Option<Request> {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let (mut len, mut chunked, mut token) = (0, false, String::new());
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).ok()? == 0 {
                return None;
            }
            let Some((k, v)) = h.trim_end().split_once(':') else { break };
            match k.to_lowercase().as_str() {
                "content-length" => len = v.trim().parse().ok()?,
                "transfer-encoding" => chunked = v.contains("chunked"),
                "authorization" => token = v.trim().trim_start_matches("Bearer ").into(),
                _ => {}
            }
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).ok()?;
        while chunked {
            let mut n = String::new();
            r.read_line(&mut n).ok()?;
            let n = usize::from_str_radix(n.trim(), 16).ok()?;
            let mut part = vec![0; n + 2];
            r.read_exact(&mut part).ok()?;
            body.extend_from_slice(&part[..n]);
            chunked = n > 0;
        }
        let mut p = line.split_whitespace();
        let (method, target) = (p.next()?.to_string(), p.next()?);
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Some(Request { method, path: path.trim_matches('/').split('/').map(dec).collect(), query: pairs(query), token, body })
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text()))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn get(&self, k: &str) -> &str {
        self.query.get(k).map_or("", String::as_str)
    }

    fn time(&self, k: &str) -> Option<DateTime<Utc>> {
        self.query.get(k).map(|t| DateTime::parse_from_rfc3339(t).unwrap_or_else(|e| panic!("{k}={t}: {e}")).to_utc())
    }
}

fn serve(s: TcpStream) {
    let (Ok(there), mut w) = (s.try_clone(), s) else { return };
    let mut r = BufReader::new(there);
    while let Some(q) = Request::read(&mut r) {
        // (whatever is wrong with a request, a test should hear of it)
        let a = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(&q))).unwrap_or(Not(400, "This makes no sense".into()));
        let (status, more, body) = match a {
            Is(Value::Null) => (204, String::new(), String::new()),
            Is(v) => (200, String::new(), v.to_string()),
            Go(status, to) => (status, format!("Location: {to}\r\n"), String::new()),
            Not(status, why) => (status, String::new(), json!({ "error": { "code": status, "message": why } }).to_string()),
            Nothing => {
                let _ = w.shutdown(Shutdown::Both);
                return;
            }
        };
        let _ = write!(w, "HTTP/1.1 {status} There\r\nContent-Type: application/json; charset=UTF-8\r\nContent-Length: {}\r\n{more}\r\n{body}", body.len());
        let _ = w.flush();
    }
}

fn person(name: &str) -> Option<Arc<Account>> {
    PEOPLE.lock().unwrap().get(name).cloned()
}

fn answer(q: &Request) -> Answer {
    let p: Vec<&str> = q.path.iter().map(String::as_str).collect();
    match (q.method.as_str(), &p[..]) {
        // (the client is called like the person who signs in, and that one says yes)
        ("GET", ["auth"]) => {
            assert!(q.get("response_type") == "code" && q.get("code_challenge_method") == "S256" && q.get("access_type") == "offline");
            assert!(["/calendar", "/tasks", "/drive.file"].iter().all(|s| q.get("scope").contains(s)));
            let a = person(q.get("client_id")).unwrap();
            let (to, state) = (q.get("redirect_uri"), enc(q.get("state")));
            if a.says_no.load(Ordering::Relaxed) {
                return Go(302, format!("{to}/?error=access_denied&state={state}"));
            }
            // (what the code is good for is in it: someone may have two of these pages open)
            Go(302, format!("{to}/?state={state}&code={}", enc(&format!("4/{}/{}", a.name, q.get("code_challenge")))))
        }
        ("POST", ["token"]) => {
            let f = pairs(&q.text());
            let a = person(&f["client_id"]).unwrap();
            if f["client_secret"] != "secret" || a.offline.load(Ordering::Relaxed) {
                return Nothing;
            }
            let oops = |why: &str| Is(json!({ "error": why, "error_description": "Bad Request" }));
            let mut now = json!({ "access_token": a.new_token(), "expires_in": 3599, "token_type": "Bearer" });
            match f["grant_type"].as_str() {
                "authorization_code" => {
                    let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(f["code_verifier"].as_bytes()));
                    if f["code"] != format!("4/{}/{hash}", a.name) || !f["redirect_uri"].starts_with("http://127.0.0.1:") {
                        return oops("invalid_grant");
                    }
                    a.signed_in.store(true, Ordering::Relaxed);
                    now["refresh_token"] = json!(a.name);
                }
                "refresh_token" if f["refresh_token"] == a.name && a.signed_in.load(Ordering::Relaxed) => {}
                _ => return oops("invalid_grant"),
            }
            Is(now)
        }
        ("POST", ["revoke"]) => {
            if let Some(a) = person(&pairs(&q.text())["token"]) {
                a.signed_in.store(false, Ordering::Relaxed);
            }
            Is(json!({}))
        }
        // (a file that's on its way: its address is enough)
        ("PUT", ["upload", name]) => Is(json!({ "id": "file1", "name": name, "mimeType": "text/plain", "webViewLink": format!("https://drive.google.com/file/d/file1/{}", q.body.len()), "iconLink": "https://example.com/i.png" })),
        _ => {
            let Some(a) = person(q.token.split('/').next().unwrap_or_default()) else { return Not(401, "Invalid Credentials".into()) };
            a.log.lock().unwrap().push(format!("{} {}", q.method, q.path[2.min(q.path.len())..].join("/")));
            if a.offline.load(Ordering::Relaxed) {
                return Nothing;
            }
            let (luck, wait) = {
                let (d, bad) = &mut *a.luck.lock().unwrap();
                (if d.often(*bad) { d.below(6) } else { -1 }, d.below(if *bad > 0 { 9 } else { 2 }))
            };
            std::thread::sleep(StdDuration::from_millis(wait as u64));
            let always = luck >= 0 && a.only_401.load(Ordering::Relaxed);
            let luck = {
                // (it isn't busy forever: the app gives up after a while, and says so)
                let mut busy = a.busy.lock().unwrap();
                let n = busy.entry(format!("{} {}", q.method, p.join("/"))).or_default();
                *n = if matches!(luck, 4 | 5) { *n + 1 } else { 0 };
                match luck {
                    _ if always => 5,
                    4 | 5 if *n > 2 => 0,
                    x => x,
                }
            };
            match luck {
                0 | 1 => Nothing,
                // (it's done, but nobody hears about it)
                2 | 3 => {
                    a.answer(q, &p);
                    Nothing
                }
                4 => Not(503, "Backend Error".into()),
                5 => {
                    a.end_tokens();
                    Not(401, "Invalid Credentials".into())
                }
                _ if !a.lets_in(&q.token) => Not(401, "Invalid Credentials".into()),
                _ if let Some(why) = a.forbidden.lock().unwrap().get(if p[0] == "upload" { "drive" } else { p[0] }) => Not(403, why.clone()),
                _ => a.answer(q, &p),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// What someone has there

pub struct Account {
    name: String,
    /// The events.
    pub g: Pretend,
    /// The list of calendars.
    pub calendars: Mutex<Vec<Value>>,
    /// Other people's, that can be added to the list.
    pub others: Mutex<Vec<Value>>,
    /// Tasks, each with the list it's in.
    pub tasks: Mutex<Vec<(String, Value)>>,
    /// So many of everything come at once.
    pub page: AtomicUsize,
    signed_in: AtomicBool,
    pub says_no: AtomicBool,
    /// So many access tokens were given out, and from which one on they work.
    given: AtomicUsize,
    valid: AtomicUsize,
    made: AtomicUsize,
    /// Nothing gets there.
    pub offline: AtomicBool,
    /// So many requests out of a hundred go wrong somehow.
    pub luck: Mutex<(Dice, i64)>,
    /// ...and it's always the token.
    only_401: AtomicBool,
    /// How many times in a row it was too busy for a request.
    busy: Mutex<HashMap<String, usize>>,
    /// What it says to every request for "calendar", "tasks" or "drive": a permission is missing.
    forbidden: Mutex<HashMap<&'static str, String>>,
    pub log: Mutex<Vec<String>>,
}

const LISTS: [(&str, &str); 2] = [("l1", "My Tasks"), ("l2", "Shopping")];

fn listed(id: &str, name: &str, role: &str, color: &str) -> Value {
    json!({ "id": id, "summary": name, "accessRole": role, "backgroundColor": color, "foregroundColor": "#000000", "timeZone": "Asia/Jerusalem", "selected": true, "defaultReminders": [] })
}

impl Account {
    /// Someone new, with these events.
    pub fn new(events: Vec<(&str, Value)>) -> Arc<Account> {
        static NR: AtomicUsize = AtomicUsize::new(0);
        let mut me = listed(ME, ME, "owner", "#9fe1e7");
        (me["primary"], me["defaultReminders"]) = (json!(true), json!([{ "method": "popup", "minutes": 10 }]));
        let a = Arc::new(Account {
            name: format!("someone{}", NR.fetch_add(1, Ordering::Relaxed)),
            g: Pretend::new(events),
            calendars: Mutex::new(vec![me, listed("work", "Work", "owner", "#d06b64"), listed("family", "Family", "writer", "#c2c2c2"), listed("holidays", "Holidays", "reader", "#16a765")]),
            others: Mutex::new(vec![listed("eve@example.com", "Eve", "reader", "#fa573c"), listed("en.japanese#holiday@group.v.calendar.google.com", "Holidays in Japan", "reader", "#0b8043")]),
            tasks: Mutex::default(),
            page: AtomicUsize::new(1000),
            signed_in: AtomicBool::new(true),
            says_no: AtomicBool::new(false),
            given: AtomicUsize::new(0),
            valid: AtomicUsize::new(0),
            made: AtomicUsize::new(0),
            offline: AtomicBool::new(false),
            luck: Mutex::new((Dice::new(1), 0)),
            only_401: AtomicBool::new(false),
            busy: Mutex::default(),
            forbidden: Mutex::default(),
            log: Mutex::default(),
        });
        PEOPLE.lock().unwrap().insert(a.name.clone(), a.clone());
        a
    }

    /// (The ones before it still work.)
    fn new_token(&self) -> String {
        format!("{}/{}", self.name, self.given.fetch_add(1, Ordering::Relaxed))
    }

    /// None of the tokens so far works any more.
    fn end_tokens(&self) {
        self.valid.store(self.given.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    fn lets_in(&self, token: &str) -> bool {
        token.split_once('/').is_some_and(|(who, nr)| who == self.name && nr.parse().is_ok_and(|n: usize| n >= self.valid.load(Ordering::Relaxed)))
    }

    fn client(&self) -> ClientCreds {
        ClientCreds { id: self.name.clone(), secret: "secret".into() }
    }

    pub fn api(&self) -> Api {
        Api::new(self.client(), self.name.clone(), None)
    }

    pub fn add_task(&self, list: &str, title: &str, due: Option<NaiveDate>) {
        let mut t = json!({ "title": title });
        if let Some(d) = due {
            t["due"] = json!(format!("{d}T00:00:00.000Z"));
        }
        self.new_task(list, t);
    }

    fn new_task(&self, list: &str, body: Value) -> Value {
        let id = format!("task{}", self.made.fetch_add(1, Ordering::Relaxed));
        let mut t = json!({ "id": id, "status": "needsAction", "selfLink": format!("https://www.googleapis.com/tasks/v1/lists/{list}/tasks/{id}"), "webViewLink": format!("https://tasks.google.com/task/{id}") });
        merge_task(&mut t, body);
        self.tasks.lock().unwrap().insert(0, (list.into(), t.clone()));
        t
    }

    /// Some of a list, and where the others are.
    fn some(&self, all: Vec<Value>, q: &Request, most: usize) -> Answer {
        let (from, n) = (q.get("pageToken").parse().unwrap_or(0), self.page.load(Ordering::Relaxed).min(most));
        let mut v = json!({ "items": all.iter().skip(from).take(n).collect::<Vec<_>>() });
        if all.len() > from + n {
            v["nextPageToken"] = json!((from + n).to_string());
        }
        Is(v)
    }

    /// The events of a calendar: one by one, between two moments.
    pub fn events(&self, cal: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Vec<Value> {
        let all = self.g.events.lock().unwrap();
        let there = |v: &Value| !gone(v) && v["recurringEventId"].as_str().is_none_or(|s| !gone(&all[&key(cal, s)]));
        let (a, b) = (min.date_naive() - Duration::days(40), max.date_naive() + Duration::days(2));
        let mut out = vec![];
        for (_, v) in all.iter().filter(|((c, _), v)| c == cal && there(v)) {
            if master_lines(v).is_empty() {
                out.push(v.clone());
                continue;
            }
            let own = occurrences(cal, v, a, b).unwrap_or_default().into_iter().filter(|e| e.end > min && e.start < max && !all.contains_key(&key(cal, &e.id)));
            out.extend(own.filter_map(|e| Pretend::find(&all, cal, &e.id)));
        }
        let when = |v: &Value| parse_event(cal, v.clone()).map(|e| (e.start.to_utc(), e.end.to_utc()));
        out.retain(|v| when(v).is_some_and(|(s, e)| s < max && (e > min || s == e && s >= min)));
        out.sort_by_key(|v| when(v).map(|w| w.0));
        out
    }

    /// The main calendar.
    fn home(&self) -> String {
        let all = self.calendars.lock().unwrap();
        all.iter().find(|c| c["primary"] == true).unwrap()["id"].as_str().unwrap().into()
    }

    fn answer(&self, q: &Request, p: &[&str]) -> Answer {
        // (that's another name of it)
        let home = self.home();
        let p: Vec<&str> = p.iter().map(|x| if *x == "primary" { &home } else { *x }).collect();
        let p = &p[..];
        let missing = || Not(404, "Not Found".into());
        let of = |e: String| Not(status_of(&e), e.split_once(": ").map_or(e.clone(), |x| x.1.into()));
        // (the way the app asks for all of these)
        let asked_well = || {
            assert_eq!((q.get("sendUpdates"), q.get("conferenceDataVersion"), q.get("supportsAttachments")), ("all", "1", "true"));
        };
        let raw = |cal: &str, id: &str| Pretend::find(&self.g.events.lock().unwrap(), cal, id);
        let role = |cal: &str| self.calendars.lock().unwrap().iter().find(|c| c["id"] == cal).map(|c| c["accessRole"].as_str().unwrap().to_string());
        // a calendar that isn't there, or can't be changed
        if let ["calendar", "v3", "calendars", cal, "events", ..] = p {
            match role(cal).as_deref() {
                None | Some("none") => return missing(),
                Some("reader") if q.method != "GET" => return Not(403, "You need to have writer access to this calendar.".into()),
                _ => {}
            }
        }
        match (q.method.as_str(), p) {
            // ---- events
            ("GET", ["calendar", "v3", "calendars", cal, "events"]) if q.get("singleEvents") == "true" => {
                assert_eq!(q.get("orderBy"), "startTime");
                let (min, max) = (q.time("timeMin").unwrap(), q.time("timeMax").unwrap());
                let what = q.get("q").to_lowercase();
                let mut v = self.events(cal, min, max);
                v.retain(|e| ["summary", "description", "location"].iter().any(|k| e[k].as_str().unwrap_or_default().to_lowercase().contains(&what)));
                let kind = q.get("eventTypes");
                v.retain(|e| kind.is_empty() || e["eventType"].as_str().unwrap_or("default") == kind);
                self.some(v, q, 2500)
            }
            ("GET", ["calendar", "v3", "calendars", cal, "events"]) => {
                let all = self.g.events.lock().unwrap();
                self.some(all.iter().filter(|((c, _), v)| c == cal && !gone(v)).map(|(_, v)| v.clone()).collect(), q, 2500)
            }
            ("GET", ["calendar", "v3", "calendars", cal, "events", id]) => raw(cal, id).map_or_else(missing, Is),
            ("POST", ["calendar", "v3", "calendars", cal, "events"]) => {
                asked_well();
                match self.g.insert(cal, &q.json()) {
                    Ok(e) => Is(self.meeting(cal, &e.id)),
                    Err(e) => of(e),
                }
            }
            ("POST", ["calendar", "v3", "calendars", cal, "events", "import"]) => self.g.import(cal, &q.json()).map_or_else(of, |id| Is(raw(cal, &id).unwrap())),
            ("PATCH", ["calendar", "v3", "calendars", cal, "events", id]) => {
                asked_well();
                self.g.patch(cal, id, &q.json()).map_or_else(of, |_| Is(self.meeting(cal, id)))
            }
            ("DELETE", ["calendar", "v3", "calendars", cal, "events", id]) => match raw(cal, id) {
                None => missing(),
                Some(v) if gone(&v) => Not(410, "Resource has been deleted".into()),
                Some(_) => {
                    assert_eq!(q.get("sendUpdates"), "all");
                    self.g.delete(cal, id).map_or_else(of, |_| Is(Value::Null))
                }
            },
            ("POST", ["calendar", "v3", "calendars", cal, "events", id, "move"]) => {
                let to = q.get("destination");
                if role(to).is_none_or(|r| r == "reader") {
                    return missing();
                }
                self.g.move_to(cal, id, to).map_or_else(of, |_| Is(raw(to, id).unwrap()))
            }
            // ---- the list of calendars
            ("GET", ["calendar", "v3", "users", "me", "calendarList"]) => self.some(self.calendars.lock().unwrap().clone(), q, 250),
            ("POST", ["calendar", "v3", "users", "me", "calendarList"]) => {
                let (b, mut all) = (q.json(), self.calendars.lock().unwrap());
                if all.iter().any(|c| c["id"] == b["id"]) {
                    return Not(409, "The requested identifier already exists.".into());
                }
                let mut others = self.others.lock().unwrap();
                let Some(i) = others.iter().position(|c| c["id"] == b["id"]) else { return missing() };
                let mut c = others.remove(i);
                looks(&mut c, &b, q);
                all.push(c.clone());
                Is(c)
            }
            ("PATCH", ["calendar", "v3", "users", "me", "calendarList", id]) => {
                let mut all = self.calendars.lock().unwrap();
                let Some(c) = all.iter_mut().find(|c| c["id"] == *id) else { return missing() };
                looks(c, &q.json(), q);
                Is(c.clone())
            }
            ("DELETE", ["calendar", "v3", "users", "me", "calendarList", id]) => {
                let mut all = self.calendars.lock().unwrap();
                let Some(i) = all.iter().position(|c| c["id"] == *id) else { return missing() };
                self.others.lock().unwrap().push(all.remove(i));
                Is(Value::Null)
            }
            // ---- one's own calendars
            ("POST", ["calendar", "v3", "calendars"]) => {
                let (b, id) = (q.json(), format!("c{}@group.calendar.google.com", self.made.fetch_add(1, Ordering::Relaxed)));
                let c = listed(&id, b["summary"].as_str().unwrap(), "owner", "#ac725e");
                assert_eq!(b["timeZone"], "Asia/Jerusalem");
                self.calendars.lock().unwrap().push(c);
                Is(json!({ "id": id, "summary": b["summary"] }))
            }
            ("PATCH", ["calendar", "v3", "calendars", id]) => {
                let mut all = self.calendars.lock().unwrap();
                let Some(c) = all.iter_mut().find(|c| c["id"] == *id) else { return missing() };
                if c["accessRole"] != "owner" {
                    return Not(403, "Forbidden".into());
                }
                c["summary"] = q.json()["summary"].clone();
                Is(json!({}))
            }
            ("DELETE", ["calendar", "v3", "calendars", id]) => {
                let mut all = self.calendars.lock().unwrap();
                let Some(i) = all.iter().position(|c| c["id"] == *id) else { return missing() };
                if all[i]["accessRole"] != "owner" || all[i]["primary"] == true {
                    return Not(403, "Forbidden".into());
                }
                all.remove(i);
                self.g.events.lock().unwrap().retain(|k, _| k.0 != *id);
                Is(Value::Null)
            }
            // ---- tasks
            ("GET", ["tasks", "v1", "users", "@me", "lists"]) => self.some(LISTS.iter().map(|(id, name)| json!({ "id": id, "title": name })).collect(), q, 100),
            (_, ["tasks", "v1", "lists", list, ..]) if *list != "@default" && LISTS.iter().all(|l| l.0 != *list) => missing(),
            ("GET", ["tasks", "v1", "lists", list, "tasks"]) => {
                let list = if *list == "@default" { LISTS[0].0 } else { list };
                let since = q.time("completedMin");
                let shown = |t: &Value| {
                    let done = t["status"] == "completed";
                    let recent = since.is_none_or(|s| t["completed"].as_str().is_some_and(|c| c.parse::<DateTime<Utc>>().unwrap() >= s));
                    !done && since.is_none() || done && q.get("showCompleted") != "false" && q.get("showHidden") == "true" && recent
                };
                let all = self.tasks.lock().unwrap();
                self.some(all.iter().filter(|(l, t)| l == list && shown(t)).map(|x| x.1.clone()).collect(), q, 100)
            }
            ("POST", ["tasks", "v1", "lists", list, "tasks"]) => {
                let list = if *list == "@default" { LISTS[0].0 } else { list };
                Is(self.new_task(list, q.json()))
            }
            ("PATCH", ["tasks", "v1", "lists", list, "tasks", id]) => {
                let mut all = self.tasks.lock().unwrap();
                let Some((_, t)) = all.iter_mut().find(|(l, t)| l == list && t["id"] == *id) else { return missing() };
                merge_task(t, q.json());
                Is(t.clone())
            }
            ("DELETE", ["tasks", "v1", "lists", list, "tasks", id]) => {
                let mut all = self.tasks.lock().unwrap();
                let Some(i) = all.iter().position(|(l, t)| l == list && t["id"] == *id) else { return missing() };
                all.remove(i);
                Is(Value::Null)
            }
            // ---- files
            ("POST", ["upload"]) => {
                assert_eq!(q.get("uploadType"), "resumable");
                Go(200, format!("{UPLOAD}/{}", enc(q.json()["name"].as_str().unwrap())))
            }
            _ => panic!("{} {}", q.method, q.path.join("/")),
        }
    }

    /// Makes the video call that was asked for with an event, or takes it away with it.
    fn meeting(&self, cal: &str, id: &str) -> Value {
        let mut all = self.g.events.lock().unwrap();
        let v = all.get_mut(&key(cal, id)).unwrap();
        let link = format!("https://meet.google.com/{}", id.chars().filter(|c| c.is_ascii_lowercase()).take(9).collect::<String>());
        if v["conferenceData"]["createRequest"].is_object() {
            v["conferenceData"] = json!({ "entryPoints": [{ "entryPointType": "video", "uri": link }], "conferenceId": "x" });
            v["hangoutLink"] = json!(link);
        } else if v["conferenceData"].is_null() {
            v.as_object_mut().unwrap().remove("hangoutLink");
        }
        v.clone()
    }
}

/// Changes how a calendar looks in the list.
fn looks(c: &mut Value, b: &Value, q: &Request) {
    assert!(b["backgroundColor"].is_null() || q.get("colorRgbFormat") == "true" && b["foregroundColor"].is_string());
    for (k, v) in b.as_object().unwrap() {
        assert!(["id", "selected", "summaryOverride", "backgroundColor", "foregroundColor", "defaultReminders"].contains(&k.as_str()), "{b}");
        c[k] = v.clone();
    }
}

fn merge_task(t: &mut Value, b: Value) {
    for (k, v) in b.as_object().unwrap() {
        assert!(["title", "notes", "due", "status", "completed"].contains(&k.as_str()), "{b}");
        t[k] = v.clone();
    }
    // (only the date of it is kept)
    if let Some(d) = t["due"].as_str() {
        t["due"] = json!(format!("{}T00:00:00.000Z", &d[..10]));
    }
    if t["status"] == "completed" {
        if !t["completed"].is_string() {
            t["completed"] = json!(Utc::now().to_rfc3339());
        }
    } else {
        t["completed"] = Value::Null;
    }
    t.as_object_mut().unwrap().retain(|_, v| !v.is_null() && v != "");
}

// ---------------------------------------------------------------------------
// The app

/// The app, signed in there.
pub struct Online {
    pub r: Rig,
    pub a: Arc<Account>,
}

impl Online {
    pub fn new(w: f32, h: f32, a: Arc<Account>) -> Online {
        crate::uitest::in_the_morning();
        // (with what's set by default)
        let _ = std::fs::remove_dir_all(crate::config::data_dir());
        let mut r = Rig::new(w, h, true);
        r.wait = 4;
        let app = &mut r.app;
        (app.demo, app.toast, app.client) = (false, None, Some(a.client()));
        app.calendars.clear();
        app.buckets.clear();
        app.gtasks.clear();
        app.task_lists.clear();
        app.schedule.clear();
        app.task_meta.clear();
        app.api = Some(Arc::new(a.api()));
        app.refresh();
        let mut o = Online { r, a };
        o.quiet("when it starts");
        o
    }

    /// Goes on until nothing is on its way any more, and nothing is missing that can be read.
    #[track_caller]
    pub fn quiet(&mut self, about: &str) {
        let from = Instant::now();
        let (mut calm, mut luck) = (0, None);
        while calm < 3 {
            let a = &self.r.app;
            assert!(from.elapsed() < StdDuration::from_secs(30), "{about}: {} requests, {} changes, {:?} on their way, missed: {}; {:?}", a.busy, a.changes.count(), a.pending, a.missed, self.said());
            if from.elapsed() > StdDuration::from_millis(500) && luck.is_none() {
                // (with bad luck now and then, something is always missing: the connection gets better)
                luck = Some(std::mem::take(&mut self.a.luck.lock().unwrap().1));
            }
            self.r.frames(1);
            // (what it says is still there when this PC was slow)
            self.r.app.toast.iter_mut().for_each(|t| t.at = Instant::now());
            let a = &self.r.app;
            let missing = (a.offline || a.missed) && !self.a.offline.load(Ordering::Relaxed);
            if a.busy == 0 && a.changes.count() == 0 && a.pending.is_empty() && !missing {
                calm += 1;
            } else {
                calm = 0;
                std::thread::sleep(StdDuration::from_millis(1));
            }
        }
        if let Some(l) = luck {
            self.a.luck.lock().unwrap().1 = l;
        }
    }

    pub fn said(&self) -> String {
        self.r.app.toast.as_ref().map(|t| t.msg.clone()).unwrap_or_default()
    }

    /// If someone signed out, or the sign-in expired (even if nobody has noticed yet).
    #[track_caller]
    fn sign_in_again(&mut self, about: &str) {
        self.a.offline.store(false, Ordering::Relaxed);
        let from = Instant::now();
        loop {
            match self.r.app.auth {
                AuthState::Ready if self.a.signed_in.load(Ordering::Relaxed) => return,
                AuthState::Ready if self.r.app.busy == 0 => self.r.app.refresh(),
                AuthState::SignedOut => self.r.app.start_sign_in(),
                _ => {}
            }
            assert!(from.elapsed() < StdDuration::from_secs(20), "{about}\nnot signed in: {}", self.said());
            self.r.frames(1);
            std::thread::sleep(StdDuration::from_millis(1));
        }
    }

    /// The screen shows what's there: events, calendars and tasks.
    #[track_caller]
    pub fn same(&self, about: &str) {
        let app = &self.r.app;
        let mut months: Vec<(String, Ym)> = app.loaded.iter().filter(|(c, _)| app.cal(c).is_some()).cloned().collect();
        months.sort();
        for (cal, ym) in months {
            let (a, b) = (month_start(ym), month_start(next_ym(ym)));
            let list = |v: Vec<Event>| {
                let mut v: Vec<String> = v.iter().filter(|e| e.start_date() < b && e.last_date() >= a).map(whole).collect();
                v.sort();
                v
            };
            let here = list(app.buckets.get(&(cal.clone(), ym)).cloned().unwrap_or_default());
            // (birthdays are listed apart from the main calendar they're in)
            let apart = cal == BIRTHDAYS_CAL;
            let home = if apart { self.a.home() } else { cal.clone() };
            let there = self.a.events(&home, local_midnight(a).to_utc(), local_midnight(b).to_utc());
            let there = list(there.into_iter().filter_map(|v| parse_event(&cal, v)).filter(|e| e.birthday() == apart).collect());
            differ(&here, &there, &format!("{about}\n{cal} in {ym:?}"));
        }
        let mut here: Vec<String> = app.gtasks.iter().map(task).collect();
        let mut there: Vec<String> = self.a.tasks.lock().unwrap().iter().map(|(l, t)| there_task(l, t)).collect();
        here.sort();
        there.sort();
        differ(&here, &there, &format!("{about}\ntasks"));
        // (in the same order, too)
        let luck = std::mem::take(&mut self.a.luck.lock().unwrap().1);
        let mut there = self.a.api().calendars().unwrap();
        birthdays::paint(&mut there, app.settings.birthdays_color);
        self.a.luck.lock().unwrap().1 = luck;
        let list = |v: &[Calendar]| v.iter().filter(|c| c.id != TASKS_CAL).map(|c| format!("{c:?}")).collect::<Vec<_>>();
        differ(&list(&app.calendars), &list(&there), &format!("{about}\ncalendars"));
    }

    /// Bad luck from here on, in so many of a hundred requests.
    fn luck(&self, seed: u64, bad: i64) {
        *self.a.luck.lock().unwrap() = (Dice::new(seed), bad);
    }

    /// Picks something in the menu of a calendar.
    #[track_caller]
    pub fn of_calendar(&mut self, name: &str, what: &str) {
        let p = self.r.find(name).center();
        self.r.right_click_at(p);
        self.r.click(what);
    }

    /// ...in the menu of the + next to "Other calendars".
    #[track_caller]
    fn other_calendars(&mut self, what: &str) {
        let y = self.r.find("Other calendars").center().y;
        let p = self.r.all(crate::theme::icon::ADD).into_iter().map(|b| b.center()).find(|p| (p.y - y).abs() < 10.0).unwrap();
        self.r.click_at(p);
        self.r.click(what);
    }

    /// Everything got there, and is on screen.
    #[track_caller]
    pub fn settled(&mut self, about: &str) {
        self.quiet(about);
        self.same(about);
    }
}

fn task(t: &GTask) -> String {
    format!("{}: {} | {} | {:?} {}", t.list, t.title, t.notes, t.due, if t.done { "done" } else { "" })
}

fn there_task(list: &str, t: &Value) -> String {
    let due = t["due"].as_str().map(|d| d[..10].parse().unwrap());
    let text = |k: &str| t[k].as_str().unwrap_or_default().to_string();
    task(&GTask { id: String::new(), list: list.into(), title: text("title"), notes: text("notes"), due, done: t["status"] == "completed", link: None })
}

#[track_caller]
fn differ(here: &[String], there: &[String], about: &str) {
    let only = |a: &[String], b: &[String]| a.iter().filter(|x| !b.contains(x)).take(8).cloned().collect::<Vec<_>>();
    assert!(here == there, "{about}\non screen: {:#?}\nat Google: {:#?}\n{} and {}", only(here, there), only(there, here), here.len(), there.len());
}

/// A file on this PC.
fn new_file(name: &str, text: &str) -> PathBuf {
    let dir = crate::config::data_dir().join("files");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
    dir.join(name)
}

fn today() -> NaiveDate {
    right_now().date_naive()
}

// ---------------------------------------------------------------------------

/// Everything is there when the app starts, also when it comes in many parts.
#[test]
fn what_is_there_comes_in() {
    let a = Account::new(some_events(&mut Dice::new(5)));
    a.add_task("l1", "Buy milk", Some(today()));
    a.add_task("l2", "Bread", None);
    a.page.store(3, Ordering::Relaxed);
    let mut o = Online::new(1250.0, 860.0, a);
    o.same("at first");
    assert!(o.r.has("Holidays") && o.r.has("Buy milk") && o.r.has("Bread"));
    assert_eq!(o.r.app.calendars.iter().map(|c| (c.name.as_str(), c.writable, c.owner)).collect::<Vec<_>>(), [(ME, true, true), ("Family", true, false), ("Work", true, true), ("Holidays", false, false), ("Birthdays", false, false), ("Tasks", false, false)]);
    // another month
    for view in [View::Month, View::Year, View::Schedule, View::Day] {
        o.r.app.settings.view = view;
        o.r.key(Key::J);
        o.quiet("another view");
        o.same("another view");
    }
    // something new, from another place
    o.a.g.insert("work", &single("other0", "From my phone", today(), 600, 60)).unwrap();
    o.a.add_task("l1", "Also from there", None);
    o.r.key(Key::T);
    o.r.key(Key::R);
    o.quiet("after a refresh");
    o.same("after a refresh");
    assert!(o.r.has("From my phone") && o.r.has("Also from there"));
}

/// A click on the today widget (or on a reminder) for an event the window doesn't know yet, or one
/// that isn't there any more.
#[test]
fn an_event_from_outside_the_window() {
    use crate::handoff::{Wanted, want};
    let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60)), ("work", single("call0", "Call", today(), 780, 60))]);
    let mut o = Online::new(1250.0, 900.0, a.clone());
    let wanted = |cal: &str, id: &str, day: i64| Wanted { key: (cal.into(), id.into()), day: today() + Duration::days(day) };
    let card = |o: &Online| o.r.app.popup.as_ref().map(|p| p.key.1.clone());
    // it's new, and the helper heard of it first
    a.g.insert("work", &single("fresh0", "From my phone", today(), 900, 60)).unwrap();
    want(wanted("work", "fresh0", 0));
    o.quiet("it's new");
    assert_eq!(card(&o).as_deref(), Some("fresh0"));
    // far away, so that month isn't here yet
    a.g.insert("family", &single("far00", "Wedding", today() + Duration::days(200), 900, 60)).unwrap();
    want(wanted("family", "far00", 200));
    o.quiet("far away");
    assert_eq!((card(&o).as_deref(), o.r.app.looking.is_some()), (Some("far00"), false));
    o.r.key(Key::Escape);
    // it's gone
    o.r.app.toast = None;
    want(wanted("work", "gone0", 0));
    o.quiet("it's gone");
    assert_eq!((o.said().as_str(), card(&o)), ("It isn't in your calendar any more.", None));
    assert!(o.r.app.cursor == today() && o.r.app.looking.is_none());
    // without a connection nobody knows that. Once it's back, there it is.
    o.r.app.toast = None;
    a.offline.store(true, Ordering::Relaxed);
    a.g.insert("work", &single("fresh1", "Also from my phone", today(), 1000, 60)).unwrap();
    want(wanted("work", "fresh1", 0));
    let from = Instant::now();
    while from.elapsed() < StdDuration::from_millis(500) {
        o.r.frames(1);
        assert_eq!((o.said() == "It isn't in your calendar any more.", card(&o)), (false, None));
    }
    assert!(o.r.app.offline && o.r.app.looking.is_some());
    a.offline.store(false, Ordering::Relaxed);
    o.quiet("back online");
    assert_eq!(card(&o).as_deref(), Some("fresh1"));
}

/// A task is ticked off in the today widget: the calendar that's open shows that.
#[test]
fn ticked_off_in_the_widget() {
    let a = Account::new(vec![]);
    a.add_task("l1", "Buy milk", Some(today()));
    let mut o = Online::new(1250.0, 900.0, a.clone());
    let id = o.r.app.gtasks[0].id.clone();
    for done in [true, false] {
        assert!(o.r.has("Buy milk") && o.r.app.gtasks[0].done != done);
        let body = if done { json!({ "status": "completed" }) } else { json!({ "status": "needsAction", "completed": null }) };
        a.api().patch_task("l1", &id, &body).unwrap();
        crate::handoff::ticked();
        o.quiet("ticked off in the widget");
        o.same("ticked off in the widget");
        assert_eq!(o.r.app.gtasks[0].done, done);
    }
}

/// Switching the today widget on and off.
#[test]
fn the_widgets_setting() {
    use crate::widget::Saved;
    let mut o = Online::new(1250.0, 900.0, Account::new(vec![]));
    assert!(!Saved::load().on);
    for on in [true, false, true] {
        o.r.key(Key::S);
        o.r.settle();
        o.r.click("Show today's events in a small window on the desktop");
        o.r.settle();
        assert_eq!((Saved::load().on, Saved::load().show), (on, on));
        o.r.key(Key::Escape);
    }
}

/// Signing in in the browser, out again, and when someone says no.
#[test]
fn signing_in_and_out() {
    let a = Account::new(some_events(&mut Dice::new(5)));
    let mut o = Online::new(1250.0, 900.0, a.clone());
    assert!(a.signed_in.load(Ordering::Relaxed));
    o.r.key(Key::S);
    o.r.click("Account");
    let wait = |o: &mut Online, f: &dyn Fn(&Online) -> bool| {
        let (from, mut said) = (Instant::now(), String::new());
        while !f(o) {
            assert!(from.elapsed() < StdDuration::from_secs(20), "it said {said:?}; {:?}", o.r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
            o.r.frames(1);
            said = Some(o.said()).filter(|s| !s.is_empty()).unwrap_or(said);
            std::thread::sleep(StdDuration::from_millis(1));
        }
    };
    // (what's kept of an account, some of it by the helper)
    let kept = ["cache.json", "upcoming.json", "notified.json", "snoozed.json", "left.json"].map(|f| crate::config::data_dir().join(f));
    kept.iter().for_each(|f| std::fs::write(f, "{}").unwrap());
    o.r.click("Sign out");
    assert!(o.r.has("Sign in with Google") && o.r.app.buckets.is_empty() && o.r.app.calendars.is_empty() && o.r.app.api.is_none());
    assert!(kept.iter().all(|f| !f.exists()), "nothing of it stays here");
    wait(&mut o, &|_| !a.signed_in.load(Ordering::Relaxed));
    // someone says no in the browser
    a.says_no.store(true, Ordering::Relaxed);
    o.r.click("Sign in with Google");
    wait(&mut o, &|o| o.r.has("Access was denied in the browser."));
    a.says_no.store(false, Ordering::Relaxed);
    // changes their mind while the browser is open
    let cancel = AtomicBool::new(true);
    assert_eq!(crate::auth::sign_in(&a.client(), &cancel).err().as_deref(), Some("Sign-in cancelled."));
    // and signs in after all
    o.r.app.toast = None;
    o.r.click("Sign in with Google");
    wait(&mut o, &|o| matches!(o.r.app.auth, AuthState::Ready));
    o.quiet("signed in");
    o.same("signed in");
    // a token that ends early is no reason to ask for anything
    a.end_tokens();
    o.r.key(Key::R);
    o.quiet("a new token");
    o.same("a new token");
    // Google doesn't like the new one either, for a moment
    *a.luck.lock().unwrap() = (Dice::new(1), 100);
    a.only_401.store(true, Ordering::Relaxed);
    o.r.app.toast = None;
    o.r.key(Key::R);
    wait(&mut o, &|o| o.said().starts_with("Google is busy right now"));
    *a.luck.lock().unwrap() = (Dice::new(1), 0);
    o.quiet("busy for a moment");
    o.same("busy for a moment");
    assert!(matches!(o.r.app.auth, AuthState::Ready) && !o.r.app.offline && !o.r.app.missed);
    // the sign-in stops working (it was taken away on Google's site): the app asks for a new one
    a.signed_in.store(false, Ordering::Relaxed);
    a.end_tokens();
    o.r.key(Key::R);
    wait(&mut o, &|o| matches!(o.r.app.auth, AuthState::SignedOut));
    assert!(o.r.has("Your Google sign-in has expired."));
}

/// The sign-in expires (Google does that every week to apps in "Testing"): what was changed waits
/// for the new one, unless that's someone else's.
#[test]
fn signed_out_while_saving() {
    use crate::backend::App as _;
    let until = |o: &mut Online, about: &str, f: &dyn Fn(&Online) -> bool| {
        let from = Instant::now();
        while !f(o) {
            assert!(from.elapsed() < StdDuration::from_secs(20), "{about}: {}", o.said());
            o.r.frames(1);
            std::thread::sleep(StdDuration::from_millis(1));
        }
    };
    let expires = |a: &Account| {
        a.signed_in.store(false, Ordering::Relaxed);
        a.end_tokens();
        a.g.log.lock().unwrap().clear();
    };
    let new = || {
        let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60)), ("work", single("lunch0", "Lunch", today(), 720, 60))]);
        let o = Online::new(1250.0, 900.0, a.clone());
        (a, o)
    };
    let (a, mut o) = new();
    expires(&a);
    o.r.key(Key::C);
    o.r.typing("Swimming");
    o.r.push_key(Key::Enter);
    until(&mut o, "signed out", &|o| matches!(o.r.app.auth, AuthState::SignedOut));
    assert_eq!((o.said().as_str(), o.r.app.changes.count()), ("", 1));
    assert!(o.r.has("Your Google sign-in has expired.") && o.r.has("1 change is saved as soon as you're signed in again."));
    o.r.click("Sign in with Google");
    until(&mut o, "signed in again", &|o| o.r.app.changes.waiting && matches!(o.r.app.auth, AuthState::Ready));
    until(&mut o, "saved", &|o| o.r.app.changes.count() == 0);
    assert_eq!(o.said(), "Signed in again. Saving your change.");
    o.quiet("signed in again");
    o.same("signed in again");
    assert!(o.r.has("Swimming"));

    // a new event and one that's deleted, one after the other (and a task that waits here anyway)
    let changes = |a: &Account, o: &mut Online| {
        a.offline.store(true, Ordering::Relaxed);
        o.r.key(Key::C);
        o.r.typing("Running");
        o.r.key(Key::Enter);
        o.r.click("Lunch");
        o.r.key(Key::Delete);
        o.r.key(Key::C);
        o.r.typing("Buy bread");
        o.r.click("Task");
        o.r.key(Key::Enter);
        until(o, "without a connection", &|o| o.r.app.changes.waiting);
        assert_eq!(o.r.app.changes.count(), 2);
        expires(a);
        a.offline.store(false, Ordering::Relaxed);
        until(o, "signed out", &|o| matches!(o.r.app.auth, AuthState::SignedOut));
    };
    changes(&a, &mut o);
    o.r.frames(20);
    assert!(o.r.has("2 changes are saved as soon as you're signed in again.") && a.g.log.lock().unwrap().is_empty());
    o.r.shot("x-signed-out");
    // closing the window now says so, once
    assert!(!o.r.app.may_close());
    assert!(o.said().contains("in your Google calendar yet: Google wants you to sign in again."), "{}", o.said());
    assert!(o.r.app.may_close());
    // no, and then yes after all
    a.says_no.store(true, Ordering::Relaxed);
    o.r.click("Sign in with Google");
    until(&mut o, "no", &|o| o.r.has("Access was denied in the browser."));
    assert_eq!(o.r.app.changes.count(), 2);
    a.says_no.store(false, Ordering::Relaxed);
    o.r.click("Sign in with Google");
    until(&mut o, "yes", &|o| matches!(o.r.app.auth, AuthState::Ready));
    until(&mut o, "saved", &|o| o.r.app.changes.count() == 0);
    assert_eq!(o.said(), "Signed in again. Saving your 2 changes.");
    o.quiet("yes, saved");
    o.same("yes, saved");
    assert!(o.r.has("Swimming") && o.r.has("Running") && o.r.has("Buy bread") && o.r.has("Gym") && !o.r.has("Lunch"));
    // that sign-in is the one that's used from then on
    a.end_tokens();
    o.r.key(Key::R);
    o.quiet("a new token");
    assert!(matches!(o.r.app.auth, AuthState::Ready));

    // someone else signs in: nothing of it goes to them
    let (a, mut o) = new();
    let b = Account::new(vec![("other@example.com", single("yoga00", "Yoga", today(), 600, 60))]);
    {
        let mut c = b.calendars.lock().unwrap();
        c.iter_mut().filter(|c| c["id"] == ME).for_each(|c| c["id"] = json!("other@example.com"));
    }
    changes(&a, &mut o);
    o.r.app.client = Some(b.client());
    o.r.click("Sign in with Google");
    until(&mut o, "someone else", &|o| o.r.has("Yoga"));
    o.quiet("someone else");
    o.a = b.clone();
    o.same("someone else");
    assert_eq!(o.said(), "This is another Google account, so what you changed last wasn't saved.");
    assert!(!o.r.has("Gym") && !o.r.has("Running") && b.g.log.lock().unwrap().is_empty() && a.g.log.lock().unwrap().is_empty());
    o.r.ctrl(Key::Z);
    assert_eq!(o.said(), "Nothing to undo");
}

/// A permission is missing, or an API is turned off: there's a message with the way out, and what
/// can't be done says so.
#[test]
fn what_google_does_not_allow() {
    use crate::api::NEED_SCOPE;
    let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60))]);
    a.add_task("l1", "Buy milk", Some(today()));
    let forbid = |api: &'static str, why: &str| a.forbidden.lock().unwrap().insert(api, why.into());
    let off = |name: &str, id: &str| format!("{name} has not been used in project 12 before or it is disabled. Enable it by visiting https://console.developers.google.com/apis/api/{id}.googleapis.com/overview?project=12 then retry. If you enabled this API recently, wait a few minutes.");
    let ready = |o: &mut Online| {
        let from = Instant::now();
        while !matches!(o.r.app.auth, AuthState::Ready) {
            assert!(from.elapsed() < StdDuration::from_secs(20), "{}", o.said());
            o.r.frames(1);
            std::thread::sleep(StdDuration::from_millis(1));
        }
    };
    forbid("tasks", "Request had insufficient authentication scopes.");
    let mut o = Online::new(1250.0, 900.0, a.clone());
    assert!(o.r.has("Gym") && !o.r.has("Buy milk") && o.r.has(NEED_SCOPE));
    o.r.frames(20);
    o.r.shot("x-permission");
    // "Not now" is for good, unless it's needed
    o.r.click("Not now");
    o.r.key(Key::R);
    o.quiet("again");
    assert!(!o.r.has(NEED_SCOPE));
    o.r.key(Key::C);
    o.r.typing("Call Dan");
    o.r.click("Task");
    o.r.key(Key::Enter);
    o.r.click("Call Dan");
    o.r.click("Add to Google Tasks now");
    o.quiet("a task");
    assert!(o.r.has(NEED_SCOPE), "{}", o.said());
    assert_eq!(o.said(), "Couldn't save: a permission from Google is missing.");
    // the browser opens, and someone changes their mind: everything is as it was
    a.says_no.store(true, Ordering::Relaxed);
    o.r.click("Reconnect");
    assert!(o.r.has("Finish signing in in your browser…"));
    ready(&mut o);
    o.quiet("still signed in");
    assert!(o.r.has("Gym") && o.r.has(NEED_SCOPE) && o.said() == "Access was denied in the browser.", "{}", o.said());
    a.says_no.store(false, Ordering::Relaxed);
    a.forbidden.lock().unwrap().clear();
    o.r.click("Reconnect");
    ready(&mut o);
    o.settled("with every permission");
    assert!(o.r.has("Gym") && o.r.has("Buy milk") && !o.r.has(NEED_SCOPE));
    // an API is turned off
    crate::outside::noted();
    for (api, name, id) in [("tasks", "Google Tasks API", "tasks"), ("calendar", "Google Calendar API", "calendar-json")] {
        forbid(api, &off(name, id));
        o.r.key(Key::R);
        o.quiet(name);
        assert!(o.r.has(&format!("{name} is turned off in your Google Cloud project. Enable it, wait a minute, then Retry.")), "{name}");
        o.r.frames(20);
        o.r.shot(&format!("x-off-{api}"));
        o.r.click("Enable it");
        assert_eq!(crate::outside::noted(), [format!("https://console.developers.google.com/apis/api/{id}.googleapis.com/overview?project=12")]);
        a.forbidden.lock().unwrap().clear();
        o.r.click("Retry");
        o.settled("turned on");
        assert!(o.r.has("Gym") && o.r.has("Buy milk") && !o.r.has("Retry"));
    }
    // a file, with the editor open
    forbid("drive", &off("Google Drive API", "drive"));
    o.r.click("Gym");
    o.r.key(Key::E);
    o.r.dropped = vec![new_file("a.txt", "x")];
    o.r.frames(1);
    o.quiet("a file");
    assert_eq!(o.said(), "Couldn't add the file: Google Drive API is turned off.");
    o.r.frames(20);
    o.r.shot("x-off-drive");
    o.r.click("Not now");
    assert!(o.r.app.editor.as_ref().is_some_and(|e| e.uploads.is_empty()));
}

/// No connection for a while: changes wait, and all of them get there once it's back.
#[test]
fn without_a_connection() {
    let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60)), ("work", single("call0", "Call", today(), 780, 60))]);
    a.add_task("l1", "Buy milk", None);
    let mut o = Online::new(1250.0, 900.0, a.clone());
    a.offline.store(true, Ordering::Relaxed);
    let at = |o: &Online, t: &str| o.r.find(t).center();
    // an event is renamed, another one goes, a new one comes, a task is ticked off
    let p = at(&o, "Gym");
    o.r.click_at(p);
    o.r.key(Key::E);
    o.r.typing(" and sauna");
    o.r.ctrl(Key::Enter);
    let from = Instant::now();
    while !o.r.app.offline {
        assert!(from.elapsed() < StdDuration::from_secs(10));
        o.r.frames(1);
        std::thread::sleep(StdDuration::from_millis(1));
    }
    assert!(o.said().starts_with("No internet connection. Your change is kept here"), "{}", o.said());
    assert!(o.r.has("Undo") && o.r.has("Offline · 1 to save"));
    let p = at(&o, "Call");
    o.r.click_at(p);
    o.r.key(Key::Delete);
    o.r.key(Key::C);
    o.r.typing("Lunch");
    o.r.key(Key::Enter);
    let milk = at(&o, "Buy milk");
    let mark = o.r.all("\u{e73a}").into_iter().chain(o.r.all("\u{ea3a}")).chain(o.r.all("\u{e739}")).map(|b| b.center()).find(|c| (c.y - milk.y).abs() < 8.0);
    o.r.click_at(mark.unwrap_or(pos2(milk.x - 60.0, milk.y)));
    assert!(o.r.app.changes.count() == 4 && o.r.has("Offline · 4 to save"), "{} {:?}", o.r.app.changes.count(), o.said());
    assert!(o.r.has("Gym and sauna") && !o.r.has("Call") && o.r.has("Lunch"));
    // the last one is taken back while it waits
    o.r.ctrl(Key::Z);
    assert!(a.g.log.lock().unwrap().is_empty());
    o.r.app.toast = None;
    a.offline.store(false, Ordering::Relaxed);
    o.quiet("back online");
    o.same("back online");
    assert!(!o.r.app.offline && !o.r.has("Offline") && o.r.has("Gym and sauna") && o.r.has("Lunch") && o.r.has("Buy milk"));
    assert!(o.said().starts_with("Back online"), "{}", o.said());
    // closing the window without a connection: it says so once, then lets go
    a.offline.store(true, Ordering::Relaxed);
    let p = at(&o, "Lunch");
    o.r.click_at(p);
    o.r.key(Key::Delete);
    let from = Instant::now();
    while !o.r.app.changes.waiting {
        assert!(from.elapsed() < StdDuration::from_secs(10));
        o.r.frames(1);
        std::thread::sleep(StdDuration::from_millis(1));
    }
    use crate::backend::{App as _, Closed};
    assert!(matches!(o.r.app.closed(StdDuration::ZERO), Closed::Show));
    assert!(o.said().starts_with("1 change isn't in your Google calendar yet"), "{}", o.said());
    assert!(matches!(o.r.app.closed(StdDuration::ZERO), Closed::Exit));
}

/// What's done to the list of calendars gets to Google, once, however bad the connection is.
#[test]
fn the_list_of_calendars() {
    for seed in seeds(1, 3) {
        let bad = [0, 30, 60][seed as usize % 3];
        let a = Account::new(some_events(&mut Dice::new(seed)));
        let mut o = Online::new(1250.0, 980.0, a.clone());
        o.luck(seed, bad);
        let there = |id: &str| a.calendars.lock().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap_or_default();
        let called = |name: &str| a.calendars.lock().unwrap().iter().filter(|c| c["summary"] == name).count();
        let t = |what: &str| format!("seed {seed} ({bad}%): {what}");
        // a name: yours for everyone, another one just in the list
        for (from, to) in [("Work", "עבודה"), ("Family", "Home")] {
            o.of_calendar(from, "Rename…");
            o.r.ctrl(Key::A);
            o.r.typing(to);
            o.r.key(Key::Enter);
        }
        o.of_calendar("Home", "Default notifications…");
        o.r.click("Add notification");
        o.r.click("Save");
        o.settled(&t("other names"));
        assert_eq!((&there("work")["summary"], &there("work")["summaryOverride"]), (&json!("עבודה"), &Value::Null));
        assert_eq!((&there("family")["summary"], &there("family")["summaryOverride"]), (&json!("Family"), &json!("Home")));
        assert_eq!(there("family")["defaultReminders"], json!([{ "method": "popup", "minutes": 10 }]));
        // each color comes back the way it was picked
        for hex in crate::calendars::COLORS.iter().take(if bad > 0 { 2 } else { 24 }) {
            let c = [(hex >> 16) as u8, (hex >> 8) as u8, *hex as u8];
            o.r.app.change_calendar(CalChange::Color("work".into(), c), "");
            o.settled(&t(&format!("{hex:06x}")));
            assert_eq!(o.r.app.cal("work").unwrap().color, c);
        }
        // off the list, and back as it was
        o.of_calendar("Home", "Remove from the list");
        o.settled(&t("removed"));
        assert!(there("family").is_null() && !o.r.has("Home"));
        o.r.ctrl(Key::Z);
        o.settled(&t("back"));
        assert_eq!((&there("family")["summaryOverride"], there("family")["defaultReminders"].as_array().unwrap().len()), (&json!("Home"), 1));
        // a new one, with an event in it
        o.other_calendars("Create a new calendar…");
        o.r.typing("Garden");
        o.r.key(Key::Enter);
        o.settled(&t("a new one"));
        assert_eq!((called("Garden"), o.r.has("Garden")), (1, true), "{}", t("a new one"));
        let garden = o.r.app.calendars.iter().find(|c| c.name == "Garden").unwrap().id.clone();
        o.r.key(Key::C);
        o.r.typing("Planting");
        o.r.click(ME);
        o.r.click("Garden");
        o.r.key(Key::Enter);
        o.settled(&t("an event in it"));
        assert_eq!(a.g.events.lock().unwrap().iter().filter(|((c, _), v)| *c == garden && v["summary"] == "Planting" && !gone(v)).count(), 1);
        // someone else's
        o.other_calendars("Subscribe to a calendar…");
        o.r.typing("eve@example.com");
        o.r.key(Key::Enter);
        o.settled(&t("someone else's"));
        assert!(o.r.has("Eve"), "{}: {} {:?}", t("someone else's"), o.said(), o.r.app.calendars.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
        o.other_calendars("Subscribe to a calendar…");
        o.r.typing("nobody@example.com");
        o.r.key(Key::Enter);
        o.quiet(&t("nobody's"));
        assert_eq!(o.said(), "There's no calendar nobody@example.com that's shared with you.", "{}", t("nobody's"));
        o.same(&t("nobody's"));
        // it goes, with what's in it
        o.of_calendar("Garden", "Delete…");
        o.r.click("Delete");
        o.settled(&t("deleted"));
        assert!(called("Garden") == 0 && !o.r.has("Garden") && !o.r.has("Planting"));
    }
}

/// A file with events is imported, imported again, and taken back.
#[test]
fn a_file_comes_in() {
    for seed in seeds(1, 3) {
        let bad = [0, 30, 60][seed as usize % 3];
        let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60))]);
        let mut o = Online::new(1250.0, 820.0, a.clone());
        o.luck(seed, bad);
        let t = |what: &str| format!("seed {seed} ({bad}%): {what}");
        let d = |n: i64| (today() + Duration::days(n)).format("%Y%m%d").to_string();
        let text = format!(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:one\nSUMMARY:רופא שיניים\nLOCATION:Main street 5\nDTSTART;TZID=Asia/Jerusalem:{}T090000\nDTEND;TZID=Asia/Jerusalem:{0}T093000\nEND:VEVENT\nBEGIN:VEVENT\nUID:two\nSUMMARY:Class\nDTSTART;TZID=Asia/Jerusalem:{}T180000\nDTEND;TZID=Asia/Jerusalem:{1}T190000\nRRULE:FREQ=DAILY;COUNT=4\nEXDATE;TZID=Asia/Jerusalem:{}T180000\nEND:VEVENT\nBEGIN:VEVENT\nUID:three\nSUMMARY:Trip\nDTSTART;VALUE=DATE:{}\nDTEND;VALUE=DATE:{}\nEND:VEVENT\nEND:VCALENDAR\n",
            d(0), d(1), d(2), d(1), d(3)
        );
        let there = || {
            let mut v: Vec<String> = a.events("work", local_midnight(today()).to_utc(), local_midnight(today() + Duration::days(9)).to_utc()).iter().map(|e| e["summary"].as_str().unwrap().to_string()).collect();
            v.sort();
            v
        };
        let (first, others) = text.split_once("BEGIN:VEVENT\nUID:two").unwrap();
        let parts = [new_file("one.ics", &format!("{first}END:VCALENDAR\n")), new_file("others.ICS", &format!("BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:two{others}"))];
        for again in [false, true] {
            // (two files, dropped on the calendar)
            o.r.over = parts.to_vec();
            o.r.frames(2);
            assert!(o.r.has("Drop to import the events"));
            o.r.over.clear();
            o.r.dropped = if again { vec![new_file("my events.ics", &text)] } else { parts.to_vec() };
            while o.r.app.modal.is_none() {
                o.r.frames(1);
                std::thread::sleep(StdDuration::from_millis(1));
            }
            o.r.settle();
            let name = if again { "my events.ics" } else { "2 files" };
            assert!(o.r.has(&format!("3 events in {name}")), "{:?}", o.r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
            o.r.click(ME);
            o.r.click("Work");
            o.r.click("Import 3 events");
            o.settled(&t("imported"));
            assert_eq!(o.said(), if again { "These events are in your calendar already" } else { "Imported 3 events" });
            assert_eq!(there(), ["Class", "Class", "Class", "Trip", "רופא שיניים"], "{}", t("imported"));
        }
        o.r.ctrl(Key::Z);
        o.settled(&t("taken back"));
        while o.said().starts_with("Couldn't undo: Google is busy") {
            o.r.ctrl(Key::Z);
            o.settled(&t("taken back after all"));
        }
        assert!(there().is_empty() && !o.r.has("Trip"), "{}: {:?}; it says {:?}", t("taken back"), there(), o.said());
    }
}

/// Google is too busy for an Undo: that one can be tried again. (It would be the change before it
/// that's undone next.)
#[test]
fn an_undo_that_is_turned_down() {
    let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60)), ("work", single("lunch0", "Lunch", today(), 720, 60))]);
    a.add_task("l1", "Buy milk", Some(today()));
    let mut o = Online::new(1250.0, 900.0, a.clone());
    let turned_down = |o: &mut Online| {
        let busy = |on: bool| {
            a.only_401.store(on, Ordering::Relaxed);
            *a.luck.lock().unwrap() = (Dice::new(1), if on { 100 } else { 0 });
        };
        busy(true);
        o.r.ctrl(Key::Z);
        let from = Instant::now();
        while o.said() != "Couldn't undo: Google is busy right now. Try again in a moment." {
            assert!(from.elapsed() < StdDuration::from_secs(20), "{}", o.said());
            o.r.frames(1);
            std::thread::sleep(StdDuration::from_millis(1));
        }
        busy(false);
        o.settled("turned down");
    };
    for title in ["Gym", "Lunch"] {
        o.r.click(title);
        o.r.key(Key::Delete);
        o.settled(title);
    }
    turned_down(&mut o);
    assert!(!o.r.has("Gym") && !o.r.has("Lunch"));
    o.r.click("Undo");
    o.settled("once more");
    assert!(o.r.has("Lunch") && !o.r.has("Gym"));
    // it's the same with tasks, and with the list of calendars
    o.r.click("Buy milk");
    o.r.click("Mark completed");
    o.settled("a task");
    turned_down(&mut o);
    assert!(o.r.app.gtasks[0].done);
    o.r.ctrl(Key::Z);
    o.settled("a task once more");
    assert!(!o.r.app.gtasks[0].done);
    o.r.app.change_calendar(crate::calendars::CalChange::Name("work".into(), "Office".into()), "Calendar renamed");
    o.settled("a calendar");
    turned_down(&mut o);
    assert!(o.r.has("Office"));
    o.r.ctrl(Key::Z);
    o.settled("a calendar once more");
    assert!(o.r.has("Work") && !o.r.has("Gym"));
    // and then comes what was changed before all that
    o.r.ctrl(Key::Z);
    o.settled("the first one");
    assert!(o.r.has("Gym") && o.r.has("Lunch"));
    o.r.ctrl(Key::Z);
    assert_eq!(o.said(), "Nothing to undo");
}

/// Finds events in years that aren't on screen, and says so if it can't look there.
#[test]
fn searching_there() {
    let far = |id: &str, title: &str, days: i64| single(id, title, today() + Duration::days(days), 600, 60);
    let a = Account::new(vec![(ME, far("a0000", "Yoga later", 280)), ("work", far("b0000", "Yoga before", -300)), ("holidays", far("c0000", "יום היוגה", 90)), (ME, far("d0000", "Lunch", 1))]);
    a.add_task("l2", "Buy a yoga mat", None);
    let mut o = Online::new(1250.0, 860.0, a.clone());
    let search = |o: &mut Online, text: &str| {
        o.r.key(Key::Slash);
        o.r.ctrl(Key::A);
        o.r.typing(text);
        o.r.key(Key::Enter);
        o.quiet(text);
        assert!(!o.r.app.search.running);
        let mut v: Vec<String> = o.r.app.search.results.iter().flatten().map(|e| e.title.clone()).collect();
        v.sort();
        // (they are on screen, too, and tasks without a date)
        for t in &v {
            assert!(o.r.has(t), "{t}: {:?}", o.r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
        }
        assert_eq!(o.r.all("Buy a yoga mat").len(), if text == "yoga" { 2 } else { 1 }, "in the list on the left, and in the results");
        let missing = o.r.app.search.missing.clone();
        o.r.key(Key::Escape);
        (v, missing.join(", "))
    };
    let found = |v: &[&str], missing: &str| (v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), missing.to_string());
    assert_eq!(search(&mut o, "yoga"), found(&["Yoga before", "Yoga later"], ""));
    assert_eq!(search(&mut o, "יוגה"), found(&["יום היוגה"], ""));
    assert_eq!(search(&mut o, "swimming"), found(&[], ""));
    // one of the calendars can't be read
    a.calendars.lock().unwrap().iter_mut().find(|c| c["id"] == "work").unwrap()["accessRole"] = json!("none");
    assert_eq!(search(&mut o, "yoga"), found(&["Yoga later"], "Work"));
    // nor anything else
    a.offline.store(true, Ordering::Relaxed);
    assert_eq!(search(&mut o, "lunch"), found(&["Lunch"], "Google Calendar. These are from the months that are here"));
}

/// Files that are dropped on an event go to Google Drive one after the other, and from there into it.
#[test]
fn files_for_an_event() {
    let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60))]);
    let mut o = Online::new(1250.0, 900.0, a.clone());
    let (one, two) = (new_file("סיכום & more.txt", &"x".repeat(70_000)), new_file("b.pdf", "12345"));
    let over = |o: &mut Online, files: &[PathBuf], text: &str| {
        o.r.over = files.to_vec();
        o.r.frames(2);
        assert!(o.r.has(text), "{:?}", o.r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
        o.r.shot(&format!("x-drop-{}", text.split(' ').next().unwrap()));
        o.r.over.clear();
        o.r.frames(2);
        assert!(!o.r.has(text));
    };
    let drop_on = |o: &mut Online, files: &[PathBuf]| {
        o.r.dropped = files.to_vec();
        o.r.frames(1);
    };
    // nothing is open
    let nowhere = "Open an event to add files to it, or drop an .ics file here to import its events.";
    over(&mut o, &[one.clone()], nowhere);
    drop_on(&mut o, &[one.clone()]);
    assert_eq!(o.said(), nowhere);
    o.r.click("Gym");
    o.r.key(Key::E);
    over(&mut o, &[one.clone(), two.clone()], "Drop to add them to this event");
    // (the first one is on its way until this is let go)
    let wait = a.forbidden.lock().unwrap();
    drop_on(&mut o, &[one.clone(), two.clone()]);
    o.r.frames(2);
    o.r.frames(20);
    o.r.shot("x-uploading");
    assert!(o.r.has("Uploading סיכום & more.txt and 1 more…"), "{:?}", o.r.texts().iter().map(|t| t.0.clone()).collect::<Vec<_>>());
    o.r.click("Save");
    assert!(o.r.has("Wait for the attachment to finish uploading, or stop it."));
    drop(wait);
    o.quiet("two files");
    let names = |o: &Online| o.r.app.editor.as_ref().unwrap().attachments.iter().map(|a| a.title.clone()).collect::<Vec<_>>();
    assert_eq!(names(&o), ["סיכום & more.txt", "b.pdf"]);
    assert!(o.r.has("b.pdf"));
    // not that one after all
    let wait = a.forbidden.lock().unwrap();
    drop_on(&mut o, &[two.clone()]);
    o.r.frames(2);
    let p = o.r.find("Uploading b.pdf…").right_center() + vec2(22.0, 0.0);
    o.r.click_at(p);
    assert!(!o.r.has("Uploading b.pdf…"));
    drop(wait);
    o.quiet("one of them stopped");
    assert_eq!(names(&o).len(), 2);
    // a folder
    drop_on(&mut o, &[crate::config::data_dir()]);
    assert_eq!(o.said(), "Folders can't be added to an event.");
    // with the dialog, nothing is chosen
    o.r.click("Add attachment");
    while o.r.app.editor.as_ref().unwrap().picking {
        std::thread::sleep(StdDuration::from_millis(1));
        o.r.frames(1);
    }
    // too many
    let all = o.r.app.editor.as_ref().unwrap().attachments.clone();
    o.r.app.editor.as_mut().unwrap().attachments = vec![all[0].clone(); crate::files::MOST + 1];
    o.r.click("Save");
    assert!(o.r.has("An event can have 25 files at most."));
    o.r.app.editor.as_mut().unwrap().attachments = all;
    o.r.click("Save");
    o.settled("with the files");
    let there = a.g.events.lock().unwrap()[&key(ME, "gym00")]["attachments"].clone();
    let link = |n: usize| format!("https://drive.google.com/file/d/file1/{n}");
    assert_eq!([&there[0]["fileUrl"], &there[1]["fileUrl"], &there[0]["title"]], [&json!(link(70_000)), &json!(link(5)), &json!("סיכום & more.txt")]);
    // it doesn't get there
    o.r.click("Gym");
    o.r.key(Key::E);
    a.offline.store(true, Ordering::Relaxed);
    drop_on(&mut o, &[one.clone()]);
    o.quiet("without a connection");
    assert_eq!(o.said(), "Couldn't add the file: no internet connection.");
    a.offline.store(false, Ordering::Relaxed);
    // another program has it
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&two).unwrap()
    };
    drop_on(&mut o, &[two.clone()]);
    o.quiet("a locked file");
    assert!(o.said().starts_with("Couldn't read b.pdf: "), "{}", o.said());
    drop(lock);
    // the token is too old by then: it gets a new one
    a.end_tokens();
    o.r.app.toast = None;
    drop_on(&mut o, &[one.clone()]);
    o.quiet("with an old token");
    assert_eq!((names(&o).len(), o.said().as_str()), (3, ""));
    // Google wants them to sign in again: the files wait for that
    let expires = |a: &Account| {
        a.signed_in.store(false, Ordering::Relaxed);
        a.end_tokens();
    };
    expires(&a);
    drop_on(&mut o, &[two.clone(), one.clone()]);
    o.sign_in_again("with files on their way");
    o.quiet("signed in again");
    assert_eq!(names(&o)[3..], ["b.pdf", "סיכום & more.txt"]);
    o.r.key(Key::Escape);
    // tasks can't have any
    o.r.key(Key::C);
    o.r.click("Task");
    o.r.click("More options");
    assert!(o.r.app.editor.as_ref().is_some_and(|e| e.task));
    over(&mut o, &[one.clone()], "Google Tasks can't keep files.");
    o.r.click("Event");
    // someone else signs in: their Drive doesn't get any
    let b = Account::new(vec![("other@example.com", single("yoga00", "Yoga", today(), 600, 60))]);
    b.calendars.lock().unwrap().iter_mut().filter(|c| c["id"] == ME).for_each(|c| c["id"] = json!("other@example.com"));
    expires(&a);
    drop_on(&mut o, &[one.clone(), two.clone()]);
    o.r.app.client = Some(b.client());
    o.a = b.clone();
    b.signed_in.store(false, Ordering::Relaxed);
    o.sign_in_again("as someone else");
    o.quiet("someone else");
    assert!(o.r.has("Yoga") && o.r.app.editor.is_none());
    assert!(!b.log.lock().unwrap().iter().any(|l| l.starts_with("POST")), "{:?}", b.log.lock().unwrap());
}

/// A plan from "Plan my days" gets there as a whole or not at all, and can be taken back.
#[test]
fn a_plan_gets_there() {
    use crate::planner::{Activity, Often, PlanSettings, When};
    for seed in seeds(1, 3) {
        let bad = [0, 20, 40][seed as usize % 3];
        let a = Account::new(vec![(ME, single("gym00", "Gym", today(), 600, 60))]);
        NOW.set(today().and_hms_opt(7, 0, 0));
        let mut o = Online::new(1250.0, 900.0, a.clone());
        let t = |what: &str| format!("seed {seed} ({bad}%): {what}");
        let there = || a.g.events.lock().unwrap().iter().filter(|(_, v)| !gone(v) && v["summary"] != "Gym").count();
        let acts = vec![Activity::new("Study", 2.0, Often::Daily, When::Any, "9"), Activity::new("לקרוא", 0.5, Often::Daily, When::Any, "5")];
        let cfg = PlanSettings { days: 3, day_start: 480, day_end: 1200, vary: false, hint_done: true, acts, ..Default::default() };
        o.r.app.planner = Some(crate::planui::PlanUi::new(cfg, today()));
        o.r.app.planner.as_mut().unwrap().cfg.number();
        o.r.app.open_planner();
        o.r.settle();
        let n = o.r.app.planner.as_ref().unwrap().plan.sessions.len();
        o.luck(seed, bad);
        let mut tries = 0;
        let added = loop {
            tries += 1;
            assert!(tries < 60, "{}: {}", t("it never gets there"), o.said());
            let before = there();
            o.r.ctrl(Key::Enter);
            o.settled(&t("added"));
            // (what's left of a failed one isn't added again)
            if let Some(k) = o.said().strip_prefix("Added ") {
                break k.split(' ').next().unwrap().parse::<usize>().unwrap();
            }
            // (all of it was taken back, or it says that some of it may be left; what an earlier try
            // left there is part of the plan by now)
            assert!(o.said().starts_with("Couldn't add the plan"), "{}: {}", t("added"), o.said());
            assert!(there() == before || o.said().contains("Some of it may be in your calendar"), "{}: {before} before, {} left, {}", t("failed"), there(), o.said());
            o.r.app.open_planner();
            o.r.settle();
        };
        assert_eq!((there(), o.r.has("Study")), (n, true));
        o.r.click("Undo");
        o.settled(&t("taken back"));
        assert!(there() == n - added || o.said().starts_with("Couldn't undo all of it"), "{}: {}", t("taken back"), o.said());
    }
}

/// Tasks: new, done, another name, another list, gone, and back.
#[test]
fn what_is_done_to_tasks() {
    for seed in seeds(1, 3) {
        let bad = [0, 30, 60][seed as usize % 3];
        let a = Account::new(vec![]);
        a.add_task("l1", "Buy milk", Some(today()));
        let mut o = Online::new(1250.0, 900.0, a.clone());
        o.luck(seed, bad);
        let t = |what: &str| format!("seed {seed} ({bad}%): {what}");
        let there = || {
            let mut v: Vec<String> = a.tasks.lock().unwrap().iter().map(|(l, t)| format!("{l}: {}{}", t["title"].as_str().unwrap(), if t["status"] == "completed" { " done" } else { "" })).collect();
            v.sort();
            v
        };
        o.r.key(Key::C);
        o.r.typing("Call Dan");
        o.r.click("Task");
        o.r.key(Key::Enter);
        // (one with a time waits here until then)
        assert!(o.said().starts_with("Task will appear in Google Tasks on") && o.r.app.schedule.len() == 1, "{}", o.said());
        o.r.click("Call Dan");
        o.r.click("Add to Google Tasks now");
        o.settled(&t("a new one"));
        assert_eq!(there(), ["l1: Buy milk", "l1: Call Dan"], "{}", t("a new one"));
        o.r.click("Buy milk");
        o.r.click("Mark completed");
        o.settled(&t("done"));
        assert_eq!(there(), ["l1: Buy milk done", "l1: Call Dan"], "{}", t("done"));
        o.r.ctrl(Key::Z);
        o.settled(&t("not done"));
        assert_eq!(there(), ["l1: Buy milk", "l1: Call Dan"], "{}", t("not done"));
        // another name in another list
        o.r.click("Buy milk");
        o.r.key(Key::E);
        o.r.ctrl(Key::A);
        o.r.typing("לקנות חלב");
        o.r.click("My Tasks");
        o.r.click("Shopping");
        o.r.click("Save");
        o.settled(&t("another list"));
        assert_eq!(there(), ["l1: Call Dan", "l2: לקנות חלב"], "{}", t("another list"));
        o.r.ctrl(Key::Z);
        o.settled(&t("back in the list"));
        assert_eq!(there(), ["l1: Buy milk", "l1: Call Dan"], "{}", t("back in the list"));
        o.r.click("Call Dan");
        o.r.key(Key::Delete);
        o.settled(&t("deleted"));
        assert_eq!(there(), ["l1: Buy milk"], "{}", t("deleted"));
        o.r.ctrl(Key::Z);
        o.settled(&t("back again"));
        assert_eq!(there(), ["l1: Buy milk", "l1: Call Dan"], "{}", t("back again"));
    }
}

/// Clicks and types at random with a bad connection, while things change from elsewhere, too. In
/// the end the screen shows what's at Google.
#[test]
fn used_at_random_online() {
    for seed in seeds(2, 7) {
        let d = &mut Dice::new(seed + 777);
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap() + Duration::days(d.below(800));
        NOW.set(day.and_hms_opt(d.below(24) as u32, d.below(60) as u32, 0));
        let (w, h) = d.one(&[(1250.0, 820.0), (900.0, 600.0), (1700.0, 1000.0)]);
        let a = Account::new(some_events(d));
        for (l, t, n) in [("l1", "Buy milk", Some(0)), ("l1", "Call Dan", Some(-3)), ("l2", "Bread", None), ("l1", "חלב", Some(2))] {
            a.add_task(l, t, n.map(|n| today() + Duration::days(n)));
        }
        a.page.store(d.one(&[4, 30, 1000]), Ordering::Relaxed);
        a.g.strict.store(d.often(50), Ordering::Relaxed);
        let mut o = Online::new(w, h, a.clone());
        *a.luck.lock().unwrap() = (Dice::new(seed), d.one(&[0, 10, 30]));
        o.same("at first");
        assert!(!o.r.app.loaded.is_empty());
        let mut did: Vec<String> = vec![];
        for _ in 0..60 {
            let what = match d.below(40) {
                5 if d.often(40) => {
                    a.signed_in.store(false, Ordering::Relaxed);
                    a.end_tokens();
                    "the sign-in expired".into()
                }
                0 | 1 => {
                    let off = !a.offline.load(Ordering::Relaxed);
                    a.offline.store(off, Ordering::Relaxed);
                    format!("offline: {off}")
                }
                2 => elsewhere(&a, d),
                3 => {
                    o.r.app.refresh();
                    "refresh".into()
                }
                4 => {
                    // (as if it took its time)
                    std::thread::sleep(StdDuration::from_millis(30));
                    "wait".into()
                }
                6 => {
                    let at = today().and_hms_opt(d.below(24) as u32, 0, 0).unwrap() + Duration::days(d.below(9));
                    let ics = format!("BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:dropped{}\nSUMMARY:Dropped\nDTSTART:{}\nEND:VEVENT\nEND:VCALENDAR\n", d.below(3), at.format("%Y%m%dT%H%M%SZ"));
                    let files = [new_file("a.txt", "x"), new_file("b.ics", &ics)];
                    // (mostly on an event that's open, or on the calendar)
                    let some = d.one(&[0..1, 1..2, 0..2]);
                    let all: Vec<Event> = o.r.app.buckets.values().flatten().filter(|e| o.r.app.cal(&e.cal_id).is_some_and(|c| c.writable)).cloned().collect();
                    let on = d.often(60).then(|| all.get(d.below(all.len().max(1) as i64) as usize)).flatten();
                    if d.often(80) {
                        (0..4).for_each(|_| o.r.key(Key::Escape));
                    }
                    if let Some(e) = on {
                        o.r.app.actions.push(crate::app::Action::Edit(e.key()));
                        o.r.frames(2);
                    }
                    o.r.dropped = files[some.clone()].to_vec();
                    o.r.frames(1);
                    std::thread::sleep(StdDuration::from_millis(d.one(&[0, 20])));
                    o.r.frames(3);
                    if d.often(70) {
                        o.r.key(Key::Enter);
                    }
                    format!("files {some:?} dropped on {:?}", on.map(|e| &e.title))
                }
                7 => {
                    // (the widget's helper has told Google, and tells this window)
                    let mut v = a.tasks.lock().unwrap();
                    let n = d.below(v.len().max(1) as i64) as usize;
                    let said = v.get_mut(n).filter(|(_, t)| !gone(t)).map(|(_, t)| {
                        let done = t["status"] != "completed";
                        merge_task(t, if done { json!({ "status": "completed" }) } else { json!({ "status": "needsAction", "completed": null }) });
                        format!("{} {done}", t["title"])
                    });
                    crate::handoff::ticked();
                    format!("ticked in the widget: {said:?}")
                }
                _ => anything(&mut o.r, d),
            };
            did.push(format!("{what} [{}]", o.said()));
            if std::env::var("SAY").is_ok() {
                eprintln!("{}", did[did.len() - 1]);
            }
            let about = format!("seed {seed}:\n{}", did[did.len().saturating_sub(9)..].join("\n"));
            // someone signed out in the settings, or the sign-in expired
            if !matches!(o.r.app.auth, AuthState::Ready) {
                o.sign_in_again(&about);
            }
            if d.often(15) && !a.offline.load(Ordering::Relaxed) {
                o.sign_in_again(&about);
                o.quiet(&about);
                // (changes from elsewhere show up at the next sync)
                if !did.iter().any(|s| s.starts_with("elsewhere")) {
                    o.same(&about);
                }
            }
        }
        let about = format!("seed {seed}, in the end:\n{}", did[did.len().saturating_sub(20)..].join("\n"));
        o.sign_in_again(&about);
        // (what isn't on screen isn't read)
        o.r.app.search = Default::default();
        o.r.app.settings.cal_visible.clear();
        o.r.app.refresh();
        o.settled(&about);
        assert!(!o.r.app.loaded.is_empty(), "{about}: nothing was read");
        if matches!(o.r.app.modal, Some(Modal::Planner)) {
            o.r.app.modal = None;
        }
    }
}

/// Something changes at another place. Says what.
fn elsewhere(a: &Account, d: &mut Dice) -> String {
    let all: Vec<(String, String)> = a.g.events.lock().unwrap().iter().filter(|(_, v)| !gone(v)).map(|(k, _)| k.clone()).collect();
    let what = d.below(5);
    match what {
        0 | 1 if !all.is_empty() => {
            let (cal, id) = d.one(&all);
            let change = if birthdays::is(&a.g.events.lock().unwrap()[&key(&cal, &id)]) { json!({ "summary": "Mom" }) } else { json!({ "location": "Changed elsewhere" }) };
            let r = if what == 0 { a.g.patch(&cal, &id, &change).map(|_| ()) } else { a.g.delete(&cal, &id) };
            format!("elsewhere: {} {id} {:?}", if what == 0 { "changed" } else { "deleted" }, r.err())
        }
        2 => {
            a.add_task("l2", "From elsewhere", d.one(&[None, Some(today())]));
            "elsewhere: a task".into()
        }
        _ => {
            let id = format!("other{}", a.made.fetch_add(1, Ordering::Relaxed));
            a.g.insert("work", &single(&id, "Meeting", today() + Duration::days(d.below(9)), 60 * d.below(20), 60)).unwrap();
            "elsewhere: an event".into()
        }
    }
}
