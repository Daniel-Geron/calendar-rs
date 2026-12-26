//! Thin Google Calendar v3 REST client.

use crate::auth::{self, agent, enc};
use crate::birthdays::{self, BIRTHDAY, BIRTHDAYS_CAL};
use crate::config::ClientCreds;
use crate::model::{Attachment, Attendee, Calendar, Event, Reminder, modern_calendar_color};
use crate::recur::Place;
use crate::remind;
use crate::tasks::{GTask, TaskList};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Seek;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(not(test))]
const BASE: &str = "https://www.googleapis.com/calendar/v3";
#[cfg(not(test))]
const TASKS: &str = "https://tasks.googleapis.com/tasks/v1";
#[cfg(not(test))]
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
/// (Tests ask a pretend Google on this PC.)
#[cfg(test)]
use crate::nettest::{BASE, TASKS, UPLOAD};

/// Errors begin with this when Google can't be reached.
pub const NO_CONNECTION: &str = "Network error";

/// How long sending a file may take.
const UPLOAD_TIME: Duration = Duration::from_secs(20 * 60);

/// The sign-in doesn't include every permission: from before Tasks and attachments existed, or a box
/// on Google's page wasn't ticked.
pub const NEED_SCOPE: &str = "Some permissions from Google are missing (for events, tasks or files you attach). Click Reconnect and tick all of them.";
/// Prefix of errors for an API that is switched off in the user's Cloud project.
pub const API_OFF: &str = "API_OFF:";

type HttpResult = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

fn no_connection(e: impl std::fmt::Display) -> String {
    format!("{NO_CONNECTION}: {e}")
}

/// The HTTP status in an error from here ("Google Calendar error 404: Not Found"), or 0.
pub fn status_of(e: &str) -> u16 {
    let (who, rest) = e.split_once(" error ").unwrap_or_default();
    if who.starts_with("Google") { rest.get(..3).and_then(|n| n.parse().ok()).unwrap_or(0) } else { 0 }
}

/// Google is only busy: the same request can work in a moment. (Also 401: that's for a token that's
/// brand-new, or `exec` would have got one. A sign-in that ended doesn't get any: `REAUTH`.)
pub fn is_busy(status: u16, text: &str) -> bool {
    let text = text.to_lowercase();
    match status {
        401 | 429 | 500 | 502 | 503 | 504 => true,
        403 => text.contains("ratelimitexceeded") || text.contains("rate limit"),
        _ => false,
    }
}

/// An error that passes: no internet, or Google is busy.
pub fn passes(e: &str) -> bool {
    e.starts_with(NO_CONNECTION) || is_busy(status_of(e), e)
}

/// A change that didn't get through, but can go on later: when there's a connection again, or
/// when someone has signed in again.
pub fn can_wait(e: &str) -> bool {
    e.starts_with(NO_CONNECTION) || e == auth::REAUTH
}

/// What an answer that isn't OK means. `who` answered: "Google Calendar".
fn error_text(who: &str, status: u16, text: &str) -> String {
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(String::from))
        .unwrap_or_else(|| text.chars().take(200).collect());
    if status == 403 && (msg.contains("insufficient authentication scopes") || text.contains("SCOPE_INSUFFICIENT")) {
        return NEED_SCOPE.into();
    }
    if status == 403 && (msg.contains("has not been used in project") || msg.contains("is disabled")) {
        return format!("{API_OFF}{msg}");
    }
    format!("{who} error {status}: {msg}")
}

/// The name of the API that's switched off, from such an error.
pub fn api_name(e: &str) -> &'static str {
    ["Google Tasks API", "Google Drive API", "Google Calendar API"].into_iter().find(|s| e.contains(s)).unwrap_or("A Google API")
}

pub struct Api {
    access: Mutex<Access>,
    /// While one request asks for a new token, the others wait for it.
    asking: Mutex<()>,
}

/// Someone's sign-in.
struct Access {
    client: ClientCreds,
    refresh: String,
    /// What requests need, and until when it's good.
    token: Option<(String, Instant)>,
    /// Google doesn't take it any more.
    ended: bool,
    /// Which one it is: it goes up when someone signs in again.
    nr: u32,
}

impl Api {
    pub fn new(client: ClientCreds, refresh: String, token: Option<(String, u64)>) -> Self {
        let token = token.map(|(t, secs)| (t, Instant::now() + Duration::from_secs(secs)));
        Self { access: Mutex::new(Access { client, refresh, token, ended: false, nr: 0 }), asking: Mutex::new(()) }
    }

    fn access(&self) -> MutexGuard<'_, Access> {
        self.access.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Someone has signed in again: from now on it's that one.
    pub fn renew(&self, new: Api) {
        let new = new.access.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut a = self.access();
        *a = Access { nr: a.nr + 1, ..new };
    }

    /// This sign-in is no good any more. (An error that says so may be about the one before.)
    pub fn ended(&self) -> bool {
        self.access().ended
    }

    pub fn refresh_token(&self) -> String {
        self.access().refresh.clone()
    }

    fn token(&self) -> Result<String, String> {
        let _turn = self.asking.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let (client, refresh, nr) = {
                let a = self.access();
                if a.ended {
                    return Err(auth::REAUTH.into());
                }
                if let Some((t, _)) = a.token.as_ref().filter(|(_, until)| Instant::now() + Duration::from_secs(60) < *until) {
                    return Ok(t.clone());
                }
                (a.client.clone(), a.refresh.clone(), a.nr)
            };
            let answer = auth::refresh_access(&client, &refresh);
            let mut a = self.access();
            // (unless someone has signed in again meanwhile)
            if a.nr == nr {
                a.ended = answer.as_ref().is_err_and(|e| e == auth::REAUTH);
                let (t, secs) = answer?;
                a.token = Some((t.clone(), Instant::now() + Duration::from_secs(secs)));
                return Ok(t);
            }
        }
    }

    fn exec(&self, f: impl Fn(&str) -> HttpResult) -> Result<Value, String> {
        self.exec_for("Google Calendar", f)
    }

    /// `who` is asked ("Google Calendar"), for errors.
    fn exec_for(&self, who: &str, f: impl Fn(&str) -> HttpResult) -> Result<Value, String> {
        let (text, _) = self.answer(who, f)?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| format!("Bad response: {e}"))
    }

    /// Runs a request with a bearer token, and again if the token was too old or Google was busy.
    /// Gives what's in the answer, and the address in it ("Location").
    fn answer(&self, who: &str, f: impl Fn(&str) -> HttpResult) -> Result<(String, Option<String>), String> {
        let (mut new_token, mut busy) = (false, 0);
        loop {
            let tok = self.token()?;
            let mut resp = f(&format!("Bearer {tok}")).map_err(no_connection)?;
            let status = resp.status().as_u16();
            // (an answer that breaks off in the middle is no answer: not "nothing there")
            let text = resp.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(no_connection)?;
            if status == 401 {
                // too old, or taken back (another request may have got a new one meanwhile)
                self.access().token.take_if(|(t, _)| *t == tok);
                if !std::mem::replace(&mut new_token, true) {
                    continue;
                }
            }
            if is_busy(status, &text) && busy < 4 {
                // 1, 2, 4, 8 seconds, and a bit (or everything that was turned down comes back at once)
                let mut extra = [0u8];
                let _ = getrandom::fill(&mut extra);
                let second = if cfg!(test) { 4 } else { 1000 };
                std::thread::sleep(Duration::from_millis((second << busy) + second * extra[0] as u64 / 500));
                busy += 1;
                continue;
            }
            if status >= 400 {
                return Err(error_text(who, status, &text));
            }
            let to = resp.headers().get("location").and_then(|h| h.to_str().ok()).map(String::from);
            return Ok((text, to));
        }
    }

    pub fn calendars(&self) -> Result<Vec<Calendar>, String> {
        let mut out = vec![];
        let mut page: Option<String> = None;
        loop {
            let url = format!("{BASE}/users/me/calendarList");
            let p = page.clone();
            let v = self.exec(|auth| {
                let mut r = agent()
                    .get(&url)
                    .header("Authorization", auth)
                    .query("maxResults", "250");
                if let Some(p) = &p {
                    r = r.query("pageToken", p);
                }
                r.call()
            })?;
            for it in v["items"].as_array().cloned().unwrap_or_default() {
                if it["hidden"].as_bool() == Some(true) {
                    continue;
                }
                let role = it["accessRole"].as_str().unwrap_or("reader");
                out.push(Calendar {
                    id: it["id"].as_str().unwrap_or_default().to_string(),
                    name: it["summaryOverride"]
                        .as_str()
                        .or(it["summary"].as_str())
                        .unwrap_or("(untitled)")
                        .to_string(),
                    color: modern_calendar_color(it["backgroundColor"].as_str().unwrap_or("")),
                    primary: it["primary"].as_bool().unwrap_or(false),
                    writable: role == "owner" || role == "writer",
                    owner: role == "owner",
                    renamed: it["summaryOverride"].is_string(),
                    selected: it["selected"].as_bool().unwrap_or(false)
                        || it["primary"].as_bool().unwrap_or(false),
                    time_zone: it["timeZone"].as_str().map(String::from),
                    default_reminders: parse_reminders(&it["defaultReminders"]),
                });
            }
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() {
                break;
            }
        }
        if out.iter().any(|c| c.primary) {
            out.push(birthdays::calendar());
        }
        crate::calendars::sort_calendars(&mut out);
        Ok(out)
    }

    fn list_events(&self, cal_id: &str, params: &[(&str, String)]) -> Result<Vec<Event>, String> {
        let url = events_url(cal_id);
        let only = (cal_id == BIRTHDAYS_CAL).then_some(BIRTHDAY);
        let mut out = vec![];
        let mut page: Option<String> = None;
        loop {
            let p = page.clone();
            let v = self.exec(|auth| {
                let mut r = agent()
                    .get(&url)
                    .header("Authorization", auth)
                    .query("singleEvents", "true")
                    .query("orderBy", "startTime")
                    .query("maxResults", "2500");
                for (k, val) in params {
                    r = r.query(*k, val);
                }
                if let Some(t) = only {
                    r = r.query("eventTypes", t);
                }
                if let Some(p) = &p {
                    r = r.query("pageToken", p);
                }
                r.call()
            })?;
            for it in v["items"].as_array().cloned().unwrap_or_default() {
                out.extend(parse_event(cal_id, it).filter(|e| only.is_none() || e.birthday()));
            }
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() || out.len() > 10_000 {
                break;
            }
        }
        Ok(out)
    }

    pub fn events(&self, cal_id: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
        self.list_events(cal_id, &[("timeMin", min.to_rfc3339()), ("timeMax", max.to_rfc3339())])
    }

    pub fn search(&self, cal_id: &str, q: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
        self.list_events(
            cal_id,
            &[("q", q.to_string()), ("timeMin", min.to_rfc3339()), ("timeMax", max.to_rfc3339())],
        )
    }

    /// The raw JSON of an event (used for recurring series masters).
    pub fn get_raw(&self, cal_id: &str, ev_id: &str) -> Result<Value, String> {
        let url = format!("{}/{}", events_url(cal_id), enc(ev_id));
        self.exec(|auth| agent().get(&url).header("Authorization", auth).call())
    }

    pub fn insert(&self, cal_id: &str, body: &Value) -> Result<Event, String> {
        let url = events_url(cal_id);
        let v = self.exec(|auth| {
            agent()
                .post(&url)
                .header("Authorization", auth)
                .query("conferenceDataVersion", "1")
                .query("supportsAttachments", "true")
                .query("sendUpdates", "all")
                .send_json(body)
        })?;
        parse_event(cal_id, v).ok_or_else(|| "Couldn't read the new event".into())
    }

    pub fn patch(&self, cal_id: &str, ev_id: &str, body: &Value) -> Result<Event, String> {
        let url = format!("{}/{}", events_url(cal_id), enc(ev_id));
        let v = self.exec(|auth| {
            agent()
                .patch(&url)
                .header("Authorization", auth)
                .query("conferenceDataVersion", "1")
                .query("supportsAttachments", "true")
                .query("sendUpdates", "all")
                .send_json(body)
        })?;
        parse_event(cal_id, v).ok_or_else(|| "Couldn't read the changed event".into())
    }

    pub fn delete(&self, cal_id: &str, ev_id: &str) -> Result<(), String> {
        let url = format!("{}/{}", events_url(cal_id), enc(ev_id));
        match self.exec(|auth| {
            agent()
                .delete(&url)
                .header("Authorization", auth)
                .query("sendUpdates", "all")
                .call()
        }) {
            Ok(_) => Ok(()),
            // already gone
            Err(e) if matches!(status_of(&e), 404 | 410) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Brings back a deleted event (Google keeps them as "cancelled" for a while).
    /// Falls back to creating a copy.
    pub fn restore(&self, ev: &Event) -> Result<Event, String> {
        match self.patch(&ev.cal_id, &ev.id, &json!({ "status": "confirmed" })) {
            Ok(e) => Ok(e),
            // (it may have arrived: a copy would be one too many)
            Err(e) if can_wait(&e) => Err(e),
            Err(_) => self.insert(&ev.cal_id, &event_body(ev)),
        }
    }

    /// Moves an event to another calendar. Returns the moved event.
    pub fn move_to(&self, cal_id: &str, ev_id: &str, dest: &str) -> Result<Event, String> {
        let url = format!("{}/{}/move", events_url(cal_id), enc(ev_id));
        let v = self.exec(|auth| {
            agent()
                .post(&url)
                .header("Authorization", auth)
                .query("destination", dest)
                .send_empty()
        })?;
        parse_event(dest, v).ok_or_else(|| "Couldn't read the moved event".into())
    }

    pub fn set_calendar_color(&self, cal_id: &str, rgb: [u8; 3]) -> Result<(), String> {
        let url = format!("{BASE}/users/me/calendarList/{}", enc(cal_id));
        let hex = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        let body = json!({ "backgroundColor": hex, "foregroundColor": "#ffffff" });
        self.exec(|auth| {
            agent()
                .patch(&url)
                .header("Authorization", auth)
                .query("colorRgbFormat", "true")
                .send_json(&body)
        })
        .map(|_| ())
    }

    pub fn create_calendar(&self, name: &str, tz: Option<&str>) -> Result<(), String> {
        let url = format!("{BASE}/calendars");
        let mut body = json!({ "summary": name });
        if let Some(tz) = tz {
            body["timeZone"] = json!(tz);
        }
        self.exec(|auth| agent().post(&url).header("Authorization", auth).send_json(&body)).map(|_| ())
    }

    // ------------------------------------------------------------------ Google Tasks

    pub fn task_lists(&self) -> Result<Vec<TaskList>, String> {
        let url = format!("{TASKS}/users/@me/lists");
        let v = self.exec_for("Google Tasks", |auth| agent().get(&url).header("Authorization", auth).query("maxResults", "100").call())?;
        Ok(v["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|l| TaskList {
                        id: l["id"].as_str().unwrap_or_default().into(),
                        title: l["title"].as_str().unwrap_or("Tasks").into(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Every list and what's in it.
    pub fn all_tasks(&self) -> Result<(Vec<TaskList>, Vec<GTask>), String> {
        let (mut lists, mut tasks) = (self.task_lists()?, vec![]);
        let mut gone = vec![];
        for l in &lists {
            match self.tasks(&l.id) {
                Ok(t) => tasks.extend(t),
                // (deleted just now)
                Err(e) if status_of(&e) == 404 => gone.push(l.id.clone()),
                Err(e) => return Err(e),
            }
        }
        lists.retain(|l| !gone.contains(&l.id));
        Ok((lists, tasks))
    }

    /// The tasks of a list. Of a long one: what's open, and what was completed in the last year.
    pub fn tasks(&self, list: &str) -> Result<Vec<GTask>, String> {
        let page = |show: &[(&str, String)], page: Option<&str>| self.task_page(list, show, page);
        let (first, more) = page(&[("showCompleted", "true".into()), ("showHidden", "true".into())], None)?;
        if more.is_none() {
            return Ok(first);
        }
        // (it could go on for years, a hundred at a time)
        let since = (Utc::now() - chrono::Duration::days(400)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let open = vec![("showCompleted", "false".to_string())];
        let done = vec![("showCompleted", "true".to_string()), ("showHidden", "true".to_string()), ("completedMin", since)];
        let mut out: Vec<GTask> = vec![];
        for show in [open, done] {
            let mut next: Option<String> = None;
            for _ in 0..100 {
                let (tasks, more) = page(&show, next.as_deref())?;
                for t in tasks {
                    if !out.iter().any(|x| x.id == t.id) {
                        out.push(t);
                    }
                }
                next = more;
                if next.is_none() {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Up to a hundred tasks, and where the next ones are.
    fn task_page(&self, list: &str, show: &[(&str, String)], page: Option<&str>) -> Result<(Vec<GTask>, Option<String>), String> {
        let url = format!("{TASKS}/lists/{}/tasks", enc(list));
        let v = self.exec_for("Google Tasks", |auth| {
            let mut r = agent().get(&url).header("Authorization", auth).query("maxResults", "100");
            for (k, val) in show {
                r = r.query(*k, val);
            }
            if let Some(p) = page {
                r = r.query("pageToken", p);
            }
            r.call()
        })?;
        let all = v["items"].as_array().map(Vec::as_slice).unwrap_or_default();
        let tasks = all.iter().filter(|t| t["deleted"].as_bool() != Some(true)).map(|t| parse_task(list, t)).collect();
        Ok((tasks, v["nextPageToken"].as_str().map(String::from)))
    }

    pub fn insert_task(&self, list: &str, title: &str, notes: &str, due: Option<NaiveDate>) -> Result<GTask, String> {
        let url = format!("{TASKS}/lists/{}/tasks", enc(list));
        let mut body = json!({ "title": title, "notes": notes });
        if let Some(d) = due {
            body["due"] = json!(due_json(d));
        }
        let v = self.exec_for("Google Tasks", |auth| agent().post(&url).header("Authorization", auth).send_json(&body))?;
        // ("@default" has a real name, too: ".../lists/<it>/tasks/...")
        let real = v["selfLink"].as_str().and_then(|l| l.split("/lists/").nth(1)?.split('/').next()).unwrap_or(list);
        Ok(parse_task(real, &v))
    }

    pub fn patch_task(&self, list: &str, id: &str, body: &Value) -> Result<GTask, String> {
        let url = format!("{TASKS}/lists/{}/tasks/{}", enc(list), enc(id));
        let v = self.exec_for("Google Tasks", |auth| agent().patch(&url).header("Authorization", auth).send_json(body))?;
        Ok(parse_task(list, &v))
    }

    pub fn delete_task(&self, list: &str, id: &str) -> Result<(), String> {
        let url = format!("{TASKS}/lists/{}/tasks/{}", enc(list), enc(id));
        match self.exec_for("Google Tasks", |auth| agent().delete(&url).header("Authorization", auth).call()) {
            Ok(_) => Ok(()),
            Err(e) if matches!(status_of(&e), 404 | 410) => Ok(()),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------------ Drive (attachments)

    /// Uploads a local file to the user's Google Drive and returns it as an event attachment.
    pub fn upload_to_drive(&self, path: &std::path::Path) -> Result<Attachment, String> {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let file = std::fs::File::open(path).map_err(|e| format!("Couldn't read {name}: {e}"))?;
        let mime = mime_for(&name);
        let (_, to) = self.answer("Google Drive", |auth| {
            agent()
                .post(format!("{UPLOAD}"))
                .header("Authorization", auth)
                .header("X-Upload-Content-Type", mime)
                .query("uploadType", "resumable")
                .query("fields", "id,name,mimeType,webViewLink,iconLink")
                .send_json(json!({ "name": name }))
        })?;
        let to = to.ok_or("Google Drive didn't accept the upload")?;
        let v = self.exec_for("Google Drive", |auth| {
            let mut all = &file; // (it isn't read at once: it can be a big one)
            all.rewind()?;
            agent()
                .put(&to)
                .config()
                .timeout_global(Some(UPLOAD_TIME)) // (a big file on a slow line)
                .build()
                .header("Authorization", auth)
                .header("Content-Type", mime)
                .send(all)
        })?;
        Ok(Attachment {
            title: v["name"].as_str().unwrap_or(&name).to_string(),
            url: v["webViewLink"].as_str().unwrap_or_default().to_string(),
            mime: v["mimeType"].as_str().unwrap_or(mime).to_string(),
            file_id: v["id"].as_str().map(String::from),
            icon: v["iconLink"].as_str().map(String::from),
        })
    }

    /// Adds a calendar to your list: a public one, one that's shared with you, or one that was there
    /// before (it looks as it did then).
    pub fn subscribe(&self, c: &Calendar) -> Result<(), String> {
        let url = format!("{BASE}/users/me/calendarList");
        let mut body = json!({ "id": c.id, "selected": true });
        if c.renamed {
            body["summaryOverride"] = json!(c.name);
        }
        if !c.default_reminders.is_empty() {
            body["defaultReminders"] = reminders_json(false, &c.default_reminders)["overrides"].clone();
        }
        if c.color != [0; 3] {
            body["backgroundColor"] = json!(format!("#{:02x}{:02x}{:02x}", c.color[0], c.color[1], c.color[2]));
            body["foregroundColor"] = json!("#ffffff");
        }
        match self.exec(|auth| agent().post(&url).header("Authorization", auth).query("colorRgbFormat", "true").send_json(&body)) {
            Err(e) if status_of(&e) != 409 => Err(e), // (409: it's there already)
            _ => Ok(()),
        }
    }

    /// Takes a calendar off your list. (It stays where it is, and can be added again.)
    pub fn unsubscribe(&self, cal_id: &str) -> Result<(), String> {
        let url = format!("{BASE}/users/me/calendarList/{}", enc(cal_id));
        self.gone(self.exec(|auth| agent().delete(&url).header("Authorization", auth).call()))
    }

    /// Deletes a calendar you own, with everything in it, for everyone.
    pub fn delete_calendar(&self, cal_id: &str) -> Result<(), String> {
        let url = format!("{BASE}/calendars/{}", enc(cal_id));
        self.gone(self.exec(|auth| agent().delete(&url).header("Authorization", auth).call()))
    }

    fn gone(&self, r: Result<Value, String>) -> Result<(), String> {
        match r {
            Err(e) if !matches!(status_of(&e), 404 | 410) => Err(e),
            _ => Ok(()),
        }
    }

    /// Gives a calendar another name: for everyone if it's yours (`own`), otherwise just in your
    /// list. (`renamed`: it has a name in your list already, which goes before the other one.)
    pub fn rename_calendar(&self, cal_id: &str, name: &str, own: bool, renamed: bool) -> Result<(), String> {
        let patch = |what: &str, body: Value| {
            let url = format!("{BASE}/{what}/{}", enc(cal_id));
            self.exec(|auth| agent().patch(&url).header("Authorization", auth).send_json(&body)).map(|_| ())
        };
        if own {
            patch("calendars", json!({ "summary": name }))?;
        }
        if !own || renamed {
            patch("users/me/calendarList", json!({ "summaryOverride": name }))?;
        }
        Ok(())
    }

    /// The notifications events in a calendar have unless they have their own.
    pub fn set_default_reminders(&self, cal_id: &str, list: &[Reminder]) -> Result<(), String> {
        let url = format!("{BASE}/users/me/calendarList/{}", enc(cal_id));
        let body = json!({ "defaultReminders": reminders_json(false, list)["overrides"] });
        self.exec(|auth| agent().patch(&url).header("Authorization", auth).send_json(&body)).map(|_| ())
    }

    /// Adds an event from elsewhere, and gives its id. If it's in the calendar already (the same
    /// `iCalUID`) that one is replaced, so there's never a second one.
    pub fn import(&self, cal_id: &str, body: &Value) -> Result<String, String> {
        let url = format!("{}/import", events_url(cal_id));
        let v = self.exec(|auth| agent().post(&url).header("Authorization", auth).send_json(body))?;
        v["id"].as_str().map(String::from).ok_or_else(|| "Bad response: no id".into())
    }

    /// The ids of the events in a calendar, by what they're called everywhere (`iCalUID`).
    pub fn uids(&self, cal_id: &str) -> Result<HashMap<String, String>, String> {
        let url = events_url(cal_id);
        let mut out = HashMap::new();
        let mut page: Option<String> = None;
        loop {
            let v = self.exec(|auth| {
                let r = agent().get(&url).header("Authorization", auth).query("maxResults", "2500").query("fields", "nextPageToken,items(id,iCalUID,recurringEventId)");
                match &page {
                    Some(p) => r.query("pageToken", p).call(),
                    None => r.call(),
                }
            })?;
            for it in v["items"].as_array().into_iter().flatten().filter(|x| x["recurringEventId"].is_null()) {
                if let (Some(id), Some(uid)) = (it["id"].as_str(), it["iCalUID"].as_str()) {
                    out.insert(uid.to_string(), id.to_string());
                }
            }
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() {
                return Ok(out);
            }
        }
    }
}

fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// Where a calendar's events are. (Birthdays are in the main one.)
fn events_url(cal_id: &str) -> String {
    let cal = if cal_id == BIRTHDAYS_CAL { "primary".into() } else { enc(cal_id) };
    format!("{BASE}/calendars/{cal}/events")
}

pub fn due_json(d: NaiveDate) -> String {
    format!("{}T00:00:00.000Z", d.format("%Y-%m-%d"))
}

fn parse_task(list: &str, t: &Value) -> GTask {
    GTask {
        id: t["id"].as_str().unwrap_or_default().into(),
        list: list.into(),
        title: t["title"].as_str().unwrap_or_default().into(),
        notes: t["notes"].as_str().unwrap_or_default().into(),
        due: t["due"].as_str().and_then(|d| NaiveDate::parse_from_str(d.get(..10)?, "%Y-%m-%d").ok()),
        done: t["status"].as_str() == Some("completed"),
        link: t["webViewLink"].as_str().map(String::from),
    }
}

pub fn attachments_json(list: &[Attachment]) -> Value {
    json!(list
        .iter()
        .map(|a| {
            let mut v = json!({ "fileUrl": a.url, "title": a.title });
            if !a.mime.is_empty() {
                v["mimeType"] = json!(a.mime);
            }
            if let Some(i) = &a.icon {
                v["iconLink"] = json!(i);
            }
            if let Some(f) = &a.file_id {
                v["fileId"] = json!(f);
            }
            v
        })
        .collect::<Vec<_>>())
}

pub fn parse_reminders(v: &Value) -> Vec<Reminder> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|r| Reminder {
                    method: r["method"].as_str().unwrap_or("popup").to_string(),
                    minutes: r["minutes"].as_i64().unwrap_or(10),
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RawTime {
    date: Option<String>,
    date_time: Option<String>,
    time_zone: Option<String>,
}

fn parse_time(t: &RawTime) -> Option<(DateTime<Local>, bool)> {
    if let Some(dt) = &t.date_time {
        let at = match DateTime::parse_from_rfc3339(dt) {
            Ok(t) => t.to_utc(),
            // (from a calendar file: what clocks in that time zone show)
            Err(_) => Place::of(t.time_zone.as_deref()).moment(NaiveDateTime::parse_from_str(dt, "%Y-%m-%dT%H:%M:%S").ok()?),
        };
        return Some((at.with_timezone(&Local), false));
    }
    let d = NaiveDate::parse_from_str(t.date.as_deref()?, "%Y-%m-%d").ok()?;
    Some((crate::model::local_midnight(d), true))
}

/// Parses a start/end/originalStartTime object.
pub fn parse_time_value(v: &Value) -> Option<(DateTime<Local>, bool)> {
    let t: RawTime = serde_json::from_value(v.clone()).ok()?;
    parse_time(&t)
}

pub fn parse_attendees(v: &Value) -> Vec<Attendee> {
    let one = |x: &Value| Attendee {
        email: x["email"].as_str().unwrap_or_default().to_string(),
        name: x["displayName"].as_str().map(String::from),
        status: x["responseStatus"].as_str().unwrap_or("needsAction").to_string(),
        is_self: x["self"].as_bool().unwrap_or(false),
        organizer: x["organizer"].as_bool().unwrap_or(false),
        optional: x["optional"].as_bool().unwrap_or(false),
    };
    v.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

pub fn parse_attachments(v: &Value) -> Vec<Attachment> {
    let one = |x: &Value| Attachment {
        title: x["title"].as_str().unwrap_or("Attachment").to_string(),
        url: x["fileUrl"].as_str().unwrap_or_default().to_string(),
        mime: x["mimeType"].as_str().unwrap_or_default().to_string(),
        file_id: x["fileId"].as_str().map(String::from),
        icon: x["iconLink"].as_str().map(String::from),
    };
    v.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

pub fn parse_event(cal_id: &str, v: Value) -> Option<Event> {
    if v["status"].as_str() == Some("cancelled") {
        return None;
    }
    let (s, all_day) = parse_time_value(&v["start"])?;
    let (e, _) = parse_time_value(&v["end"]).unwrap_or((s, all_day));
    let s_str = |k: &str| v[k].as_str().map(String::from);
    let meet = s_str("hangoutLink").or_else(|| {
        v["conferenceData"]["entryPoints"]
            .as_array()?
            .iter()
            .find(|p| p["entryPointType"].as_str() == Some("video"))?["uri"]
            .as_str()
            .map(String::from)
    });
    let mut ev = Event {
        id: s_str("id")?,
        cal_id: cal_id.to_string(),
        title: s_str("summary").unwrap_or_default(),
        description: s_str("description").unwrap_or_default(),
        location: s_str("location").unwrap_or_default(),
        color_id: s_str("colorId"),
        link: s_str("htmlLink"),
        meet,
        all_day,
        start: s,
        end: e,
        recurring_event_id: s_str("recurringEventId"),
        orig_start: parse_time_value(&v["originalStartTime"]).map(|x| x.0),
        attendees: parse_attendees(&v["attendees"]),
        organizer: v["organizer"]["displayName"]
            .as_str()
            .or(v["organizer"]["email"].as_str())
            .map(String::from),
        self_organizer: v["organizer"]["self"].as_bool().unwrap_or(false),
        use_default_reminders: v["reminders"]["useDefault"].as_bool().unwrap_or(true),
        reminders: parse_reminders(&v["reminders"]["overrides"]),
        transparent: v["transparency"].as_str() == Some("transparent"),
        visibility: s_str("visibility").unwrap_or_else(|| "default".into()),
        guests_can_modify: v["guestsCanModify"].as_bool().unwrap_or(false),
        guests_can_invite: v["guestsCanInviteOthers"].as_bool().unwrap_or(true),
        guests_can_see: v["guestsCanSeeOtherGuests"].as_bool().unwrap_or(true),
        event_type: s_str("eventType").unwrap_or_else(|| "default".into()),
        attachments: parse_attachments(&v["attachments"]),
        planned: v["extendedProperties"]["private"][crate::planner::TAG].as_str() == Some("1"),
        notify_end: v["extendedProperties"]["private"][remind::AT_END].as_str() == Some("1"),
        contact: birthdays::whose(&v["birthdayProperties"]),
    };
    if ev.birthday() {
        birthdays::on_the_day(&mut ev);
    }
    Some(ev)
}

/// JSON for an event's start/end. Clears the other field so PATCH can switch all-day <-> timed.
/// `tz` (IANA name) is required by Google for recurring timed events.
pub fn time_json(all_day: bool, t: &DateTime<Local>) -> Value {
    time_json_tz(all_day, t, None)
}

pub fn time_json_tz(all_day: bool, t: &DateTime<Local>, tz: Option<&str>) -> Value {
    if all_day {
        json!({ "date": t.date_naive().format("%Y-%m-%d").to_string(), "dateTime": null, "timeZone": null })
    } else {
        let mut v = json!({ "dateTime": t.to_rfc3339(), "date": null });
        if let Some(tz) = tz {
            v["timeZone"] = json!(tz);
        }
        v
    }
}

/// Full JSON body that recreates `ev` (used for duplicate / undo delete).
pub fn event_body(ev: &Event) -> Value {
    let mut b = json!({
        "summary": ev.title,
        "description": ev.description,
        "location": ev.location,
        "start": strip_null(time_json(ev.all_day, &ev.start)),
        "end": strip_null(time_json(ev.all_day, &ev.end)),
        "transparency": if ev.transparent { "transparent" } else { "opaque" },
        "visibility": if ev.visibility.is_empty() { "default" } else { ev.visibility.as_str() },
        "reminders": reminders_json(ev.use_default_reminders, &ev.reminders),
    });
    if let Some(c) = &ev.color_id {
        b["colorId"] = json!(c);
    }
    let props = remind::private_props(ev);
    if !props.is_empty() {
        b["extendedProperties"] = json!({ "private": props });
    }
    if !ev.attachments.is_empty() {
        b["attachments"] = attachments_json(&ev.attachments);
    }
    if !ev.attendees.is_empty() {
        b["attendees"] = json!(ev
            .attendees
            .iter()
            .map(|a| json!({ "email": a.email, "optional": a.optional }))
            .collect::<Vec<_>>());
    }
    for (name, may, usual) in [("guestsCanModify", ev.guests_can_modify, false), ("guestsCanInviteOthers", ev.guests_can_invite, true), ("guestsCanSeeOtherGuests", ev.guests_can_see, true)] {
        if may != usual {
            b[name] = json!(may);
        }
    }
    b
}

pub fn reminders_json(use_default: bool, list: &[Reminder]) -> Value {
    if use_default {
        json!({ "useDefault": true })
    } else {
        json!({
            "useDefault": false,
            // (it has nothing for later than the start, see `birthdays::on_the_day`)
            "overrides": list.iter().filter(|r| r.minutes >= 0).map(|r| json!({ "method": r.method, "minutes": r.minutes })).collect::<Vec<_>>(),
        })
    }
}

/// Changes an event the way Google does when it's patched: private properties one by one (null
/// takes one away), everything else as a whole.
pub fn merge_event(ev: &mut Value, change: &Value) {
    for (k, v) in change.as_object().into_iter().flatten() {
        if k != "extendedProperties" {
            ev[k] = v.clone();
            continue;
        }
        for (p, x) in v["private"].as_object().into_iter().flatten() {
            ev[k]["private"][p] = x.clone();
            if let (true, Some(o)) = (x.is_null(), ev[k]["private"].as_object_mut()) {
                o.remove(p);
            }
        }
    }
}

pub fn strip_null(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timed_and_all_day_events() {
        let timed = serde_json::json!({
            "id": "abc", "status": "confirmed", "summary": "Sync", "colorId": "5",
            "htmlLink": "https://calendar.google.com/x", "hangoutLink": "https://meet.google.com/a-b-c",
            "start": {"dateTime": "2026-12-07T09:30:00+02:00"}, "end": {"dateTime": "2026-12-07T10:00:00+02:00"},
            "recurringEventId": "base",
            "attendees": [{"email": "me@x.com", "self": true, "responseStatus": "tentative"}, {"email": "o@x.com", "organizer": true, "responseStatus": "accepted"}]
        });
        let e = parse_event("cal", timed).unwrap();
        assert_eq!(e.title, "Sync");
        assert!(!e.all_day && e.recurring());
        assert_eq!((e.end - e.start).num_minutes(), 30);
        assert_eq!(e.self_status(), Some("tentative"));
        assert_eq!(e.meet.as_deref(), Some("https://meet.google.com/a-b-c"));

        let all_day = serde_json::json!({"id": "d", "start": {"date": "2026-12-10"}, "end": {"date": "2026-12-11"}});
        let e = parse_event("cal", all_day).unwrap();
        assert!(e.all_day);
        assert_eq!(e.start_date(), e.last_date());

        let cancelled = serde_json::json!({"id": "z", "status": "cancelled", "start": {"date": "2026-12-10"}, "end": {"date": "2026-12-11"}});
        assert!(parse_event("cal", cancelled).is_none());
    }

    #[test]
    fn notifying_at_the_end_is_a_private_property() {
        let json = |private: Value| json!({ "id": "a", "start": {"dateTime": "2026-12-07T09:30:00+02:00"}, "end": {"dateTime": "2026-12-07T10:00:00+02:00"}, "extendedProperties": { "private": private } });
        let mut e = parse_event("cal", json(json!({ "notifyAtEnd": "1", "dayplanner": "1" }))).unwrap();
        assert!(e.notify_end && e.planned);
        // a copy of the event has it too
        assert_eq!(event_body(&e)["extendedProperties"], json!({ "private": { "notifyAtEnd": "1", "dayplanner": "1" } }));
        e.planned = false;
        assert_eq!(event_body(&e)["extendedProperties"], json!({ "private": { "notifyAtEnd": "1" } }));
        e.notify_end = false;
        assert!(event_body(&e).get("extendedProperties").is_none());
        assert!(!parse_event("cal", json(json!({ "notifyAtEnd": "0" }))).unwrap().notify_end);
    }

    #[test]
    fn a_change_leaves_other_private_properties() {
        let mut ev = json!({ "summary": "a", "location": "b", "extendedProperties": { "private": { "dayplanner": "1", "other": "x" }, "shared": { "s": "y" } } });
        merge_event(&mut ev, &json!({ "summary": "c", "extendedProperties": { "private": { "notifyAtEnd": "1" } } }));
        assert_eq!(ev, json!({ "summary": "c", "location": "b", "extendedProperties": { "private": { "dayplanner": "1", "other": "x", "notifyAtEnd": "1" }, "shared": { "s": "y" } } }));
        merge_event(&mut ev, &json!({ "extendedProperties": { "private": { "notifyAtEnd": null } } }));
        assert_eq!(ev["extendedProperties"]["private"], json!({ "dayplanner": "1", "other": "x" }));
        // it had none yet
        let mut ev = json!({ "summary": "a" });
        merge_event(&mut ev, &json!({ "extendedProperties": { "private": { "notifyAtEnd": "1" } } }));
        assert_eq!(ev["extendedProperties"], json!({ "private": { "notifyAtEnd": "1" } }));
    }

    #[test]
    fn errors_say_what_happened() {
        let e = error_text("Google Tasks", 404, r#"{"error":{"code":404,"message":"Task not found."}}"#);
        assert_eq!((e.as_str(), status_of(&e)), ("Google Tasks error 404: Task not found.", 404));
        assert_eq!(error_text("Google Calendar", 403, r#"{"error":{"message":"Request had insufficient authentication scopes."}}"#), NEED_SCOPE);
        assert!(error_text("Google Drive", 403, r#"{"error":{"message":"Google Drive API has not been used in project 12 before or it is disabled."}}"#).starts_with(API_OFF));
        assert_eq!(status_of(&error_text("Google Calendar", 502, "<html>Bad gateway</html>")), 502);
        for other in ["Network error: dns error 404", "", "Something error 40", "Bad response: x"] {
            assert_eq!(status_of(other), 0, "{other}");
        }
        assert!(is_busy(503, "") && is_busy(403, r#"{"error":{"errors":[{"reason":"rateLimitExceeded"}],"message":"Rate Limit Exceeded"}}"#));
        assert!(!is_busy(403, r#"{"error":{"message":"Forbidden"}}"#) && !is_busy(404, "") && !is_busy(200, "") && !is_busy(0, ""));
        assert!(passes("Google Calendar error 503: Backend Error") && passes(&format!("{NO_CONNECTION}: dns")) && passes("Google Tasks error 403: Rate Limit Exceeded"));
        assert!(!passes("Google Calendar error 404: Not Found") && !passes(auth::REAUTH) && !passes(NEED_SCOPE));
        assert!(!is_busy(403, r#"{"error":{"errors":[{"reason":"quotaExceeded"}],"message":"Calendar usage limits exceeded."}}"#), "that takes hours");
    }

    #[test]
    fn time_json_clears_other_field() {
        let t = crate::model::local_midnight(chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
        let v = time_json(true, &t);
        assert_eq!(v["date"], "2026-12-07");
        assert!(v["dateTime"].is_null());
    }
}
