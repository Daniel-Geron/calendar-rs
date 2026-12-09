//! Thin Google Calendar v3 REST client.

use crate::auth::{self, REAUTH, agent, enc};
use crate::config::ClientCreds;
use crate::model::{Attachment, Attendee, Calendar, Event, Reminder, modern_calendar_color};
use crate::tasks::{GTask, TaskList};
use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BASE: &str = "https://www.googleapis.com/calendar/v3";
const TASKS: &str = "https://tasks.googleapis.com/tasks/v1";

/// The sign-in doesn't include the Tasks / Drive permission yet (signed in before they existed).
pub const NEED_SCOPE: &str = "Tasks and attachments need one more permission from Google. Use Reconnect to grant it.";
/// Prefix of errors for an API that is switched off in the user's Cloud project.
pub const API_OFF: &str = "API_OFF:";

type HttpResult = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

pub struct Api {
    client: ClientCreds,
    refresh: String,
    access: Mutex<Option<(String, Instant)>>,
}

impl Api {
    pub fn new(client: ClientCreds, refresh: String, access: Option<(String, u64)>) -> Self {
        let access = access.map(|(t, exp)| (t, Instant::now() + Duration::from_secs(exp)));
        Self { client, refresh, access: Mutex::new(access) }
    }

    pub fn refresh_token(&self) -> &str {
        &self.refresh
    }

    fn token(&self) -> Result<String, String> {
        let mut guard = self.access.lock().unwrap();
        if let Some((t, exp)) = guard.as_ref() {
            if Instant::now() + Duration::from_secs(60) < *exp {
                return Ok(t.clone());
            }
        }
        let (t, exp) = auth::refresh_access(&self.client, &self.refresh)?;
        *guard = Some((t.clone(), Instant::now() + Duration::from_secs(exp)));
        Ok(t)
    }

    /// Runs a request with a bearer token, retrying once on 401.
    fn exec(&self, f: impl Fn(&str) -> HttpResult) -> Result<Value, String> {
        for attempt in 0..2 {
            let tok = self.token()?;
            let mut resp = f(&format!("Bearer {tok}")).map_err(|e| format!("Network error: {e}"))?;
            let status = resp.status().as_u16();
            let text = resp
                .body_mut()
                .with_config()
                .limit(64 * 1024 * 1024)
                .read_to_string()
                .unwrap_or_default();
            if status == 401 && attempt == 0 {
                *self.access.lock().unwrap() = None;
                continue;
            }
            if status == 401 {
                return Err(REAUTH.into());
            }
            if status >= 400 {
                let msg = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(String::from))
                    .unwrap_or_else(|| text.chars().take(200).collect());
                if status == 403 && (msg.contains("insufficient authentication scopes") || text.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT")) {
                    return Err(NEED_SCOPE.into());
                }
                if status == 403 && (msg.contains("has not been used in project") || msg.contains("is disabled")) {
                    return Err(format!("{API_OFF}{msg}"));
                }
                return Err(format!("Google Calendar error {status}: {msg}"));
            }
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|e| format!("Bad response: {e}"));
        }
        unreachable!()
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
        // primary first, then own calendars, then the rest, alphabetically
        out.sort_by(|a, b| {
            b.primary
                .cmp(&a.primary)
                .then(b.writable.cmp(&a.writable))
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    fn list_events(&self, cal_id: &str, params: &[(&str, String)]) -> Result<Vec<Event>, String> {
        let url = format!("{BASE}/calendars/{}/events", enc(cal_id));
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
                if let Some(p) = &p {
                    r = r.query("pageToken", p);
                }
                r.call()
            })?;
            for it in v["items"].as_array().cloned().unwrap_or_default() {
                if let Some(e) = parse_event(cal_id, it) {
                    out.push(e);
                }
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

    /// Events the day planner added (tagged with a private extended property).
    pub fn planned_events(&self, cal_id: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
        self.list_events(
            cal_id,
            &[
                ("privateExtendedProperty", format!("{}=1", crate::planner::TAG)),
                ("timeMin", min.to_rfc3339()),
                ("timeMax", max.to_rfc3339()),
            ],
        )
    }

    pub fn search(&self, cal_id: &str, q: &str, min: DateTime<Utc>, max: DateTime<Utc>) -> Result<Vec<Event>, String> {
        self.list_events(
            cal_id,
            &[("q", q.to_string()), ("timeMin", min.to_rfc3339()), ("timeMax", max.to_rfc3339())],
        )
    }

    /// The raw JSON of an event (used for recurring series masters).
    pub fn get_raw(&self, cal_id: &str, ev_id: &str) -> Result<Value, String> {
        let url = format!("{BASE}/calendars/{}/events/{}", enc(cal_id), enc(ev_id));
        self.exec(|auth| agent().get(&url).header("Authorization", auth).call())
    }

    pub fn insert(&self, cal_id: &str, body: &Value) -> Result<Event, String> {
        let url = format!("{BASE}/calendars/{}/events", enc(cal_id));
        let v = self.exec(|auth| {
            agent()
                .post(&url)
                .header("Authorization", auth)
                .query("conferenceDataVersion", "1")
                .query("supportsAttachments", "true")
                .query("sendUpdates", "all")
                .send_json(body)
        })?;
        parse_event(cal_id, v).ok_or_else(|| "Could not read created event".into())
    }

    pub fn patch(&self, cal_id: &str, ev_id: &str, body: &Value) -> Result<Event, String> {
        let url = format!("{BASE}/calendars/{}/events/{}", enc(cal_id), enc(ev_id));
        let v = self.exec(|auth| {
            agent()
                .patch(&url)
                .header("Authorization", auth)
                .query("conferenceDataVersion", "1")
                .query("supportsAttachments", "true")
                .query("sendUpdates", "all")
                .send_json(body)
        })?;
        parse_event(cal_id, v).ok_or_else(|| "Could not read updated event".into())
    }

    pub fn delete(&self, cal_id: &str, ev_id: &str) -> Result<(), String> {
        let url = format!("{BASE}/calendars/{}/events/{}", enc(cal_id), enc(ev_id));
        match self.exec(|auth| {
            agent()
                .delete(&url)
                .header("Authorization", auth)
                .query("sendUpdates", "all")
                .call()
        }) {
            Ok(_) => Ok(()),
            // already gone
            Err(e) if e.contains(" 410:") || e.contains(" 404:") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Brings back a deleted event (Google keeps them as "cancelled" for a while).
    /// Falls back to creating a copy.
    pub fn restore(&self, ev: &Event) -> Result<Event, String> {
        match self.patch(&ev.cal_id, &ev.id, &json!({ "status": "confirmed" })) {
            Ok(e) => Ok(e),
            Err(_) => self.insert(&ev.cal_id, &event_body(ev)),
        }
    }

    /// Moves an event to another calendar. Returns the moved event.
    pub fn move_to(&self, cal_id: &str, ev_id: &str, dest: &str) -> Result<Event, String> {
        let url = format!("{BASE}/calendars/{}/events/{}/move", enc(cal_id), enc(ev_id));
        let v = self.exec(|auth| {
            agent()
                .post(&url)
                .header("Authorization", auth)
                .query("destination", dest)
                .send_empty()
        })?;
        parse_event(dest, v).ok_or_else(|| "Could not read moved event".into())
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
        let v = self.exec(|auth| agent().get(&url).header("Authorization", auth).query("maxResults", "100").call())?;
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

    pub fn tasks(&self, list: &str) -> Result<Vec<GTask>, String> {
        let url = format!("{TASKS}/lists/{}/tasks", enc(list));
        let mut out = vec![];
        let mut page: Option<String> = None;
        loop {
            let p = page.clone();
            let v = self.exec(|auth| {
                let mut r = agent()
                    .get(&url)
                    .header("Authorization", auth)
                    .query("maxResults", "100")
                    .query("showCompleted", "true")
                    .query("showHidden", "true");
                if let Some(p) = &p {
                    r = r.query("pageToken", p);
                }
                r.call()
            })?;
            for t in v["items"].as_array().cloned().unwrap_or_default() {
                if t["deleted"].as_bool() == Some(true) {
                    continue;
                }
                out.push(parse_task(list, &t));
            }
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() || out.len() > 5000 {
                break;
            }
        }
        Ok(out)
    }

    pub fn insert_task(&self, list: &str, title: &str, notes: &str, due: Option<NaiveDate>) -> Result<GTask, String> {
        let url = format!("{TASKS}/lists/{}/tasks", enc(list));
        let mut body = json!({ "title": title, "notes": notes });
        if let Some(d) = due {
            body["due"] = json!(due_json(d));
        }
        let v = self.exec(|auth| agent().post(&url).header("Authorization", auth).send_json(&body))?;
        Ok(parse_task(list, &v))
    }

    pub fn patch_task(&self, list: &str, id: &str, body: &Value) -> Result<GTask, String> {
        let url = format!("{TASKS}/lists/{}/tasks/{}", enc(list), enc(id));
        let v = self.exec(|auth| agent().patch(&url).header("Authorization", auth).send_json(body))?;
        Ok(parse_task(list, &v))
    }

    pub fn delete_task(&self, list: &str, id: &str) -> Result<(), String> {
        let url = format!("{TASKS}/lists/{}/tasks/{}", enc(list), enc(id));
        match self.exec(|auth| agent().delete(&url).header("Authorization", auth).call()) {
            Ok(_) => Ok(()),
            Err(e) if e.contains(" 404:") || e.contains(" 410:") => Ok(()),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------------ Drive (attachments)

    /// Uploads a local file to the user's Google Drive and returns it as an event attachment.
    pub fn upload_to_drive(&self, path: &std::path::Path) -> Result<Attachment, String> {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let bytes = std::fs::read(path).map_err(|e| format!("Could not read {name}: {e}"))?;
        let mime = mime_for(&name);
        let tok = self.token()?;
        let auth = format!("Bearer {tok}");
        let mut r = agent()
            .post("https://www.googleapis.com/upload/drive/v3/files")
            .header("Authorization", &auth)
            .header("X-Upload-Content-Type", mime)
            .query("uploadType", "resumable")
            .query("fields", "id,name,mimeType,webViewLink,iconLink")
            .send_json(json!({ "name": name }))
            .map_err(|e| format!("Network error: {e}"))?;
        if r.status().as_u16() >= 400 {
            let text = r.body_mut().read_to_string().unwrap_or_default();
            return Err(upload_error(r.status().as_u16(), &text));
        }
        let location = r
            .headers()
            .get("location")
            .and_then(|h| h.to_str().ok())
            .ok_or("Google Drive didn't accept the upload")?
            .to_string();
        let mut r = agent()
            .put(&location)
            .header("Authorization", &auth)
            .header("Content-Type", mime)
            .send(&bytes[..])
            .map_err(|e| format!("Network error: {e}"))?;
        let text = r.body_mut().read_to_string().unwrap_or_default();
        if r.status().as_u16() >= 400 {
            return Err(upload_error(r.status().as_u16(), &text));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("Bad response: {e}"))?;
        Ok(Attachment {
            title: v["name"].as_str().unwrap_or(&name).to_string(),
            url: v["webViewLink"].as_str().unwrap_or_default().to_string(),
            mime: v["mimeType"].as_str().unwrap_or(mime).to_string(),
            file_id: v["id"].as_str().map(String::from),
            icon: v["iconLink"].as_str().map(String::from),
        })
    }

    /// Adds someone else's (or a public) calendar to your list by its ID.
    pub fn subscribe(&self, cal_id: &str) -> Result<(), String> {
        let url = format!("{BASE}/users/me/calendarList");
        let body = json!({ "id": cal_id.trim() });
        self.exec(|auth| agent().post(&url).header("Authorization", auth).send_json(&body)).map(|_| ())
    }
}

fn upload_error(status: u16, text: &str) -> String {
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(String::from))
        .unwrap_or_else(|| text.chars().take(200).collect());
    if status == 403 && (msg.contains("insufficient") || text.contains("SCOPE_INSUFFICIENT")) {
        return NEED_SCOPE.into();
    }
    if status == 403 && (msg.contains("has not been used in project") || msg.contains("is disabled")) {
        return format!("{API_OFF}{msg}");
    }
    format!("Upload failed ({status}): {msg}")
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
}

fn parse_time(t: &RawTime) -> Option<(DateTime<Local>, bool)> {
    if let Some(dt) = &t.date_time {
        let p = DateTime::parse_from_rfc3339(dt).ok()?;
        return Some((p.with_timezone(&Local), false));
    }
    let d = NaiveDate::parse_from_str(t.date.as_deref()?, "%Y-%m-%d").ok()?;
    Some((crate::model::local_midnight(d), true))
}

/// Parses a start/end/originalStartTime object.
pub fn parse_time_value(v: &Value) -> Option<(DateTime<Local>, bool)> {
    let t: RawTime = serde_json::from_value(v.clone()).ok()?;
    parse_time(&t)
}

pub fn parse_event(cal_id: &str, v: Value) -> Option<Event> {
    if v["status"].as_str() == Some("cancelled") {
        return None;
    }
    let (s, all_day) = parse_time_value(&v["start"])?;
    let (e, _) = parse_time_value(&v["end"]).unwrap_or((s, all_day));
    let s_str = |k: &str| v[k].as_str().map(String::from);
    let attendees = v["attendees"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| Attendee {
                    email: x["email"].as_str().unwrap_or_default().to_string(),
                    name: x["displayName"].as_str().map(String::from),
                    status: x["responseStatus"].as_str().unwrap_or("needsAction").to_string(),
                    is_self: x["self"].as_bool().unwrap_or(false),
                    organizer: x["organizer"].as_bool().unwrap_or(false),
                    optional: x["optional"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default();
    let meet = s_str("hangoutLink").or_else(|| {
        v["conferenceData"]["entryPoints"]
            .as_array()?
            .iter()
            .find(|p| p["entryPointType"].as_str() == Some("video"))?["uri"]
            .as_str()
            .map(String::from)
    });
    Some(Event {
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
        attendees,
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
        attachments: v["attachments"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| Attachment {
                        title: x["title"].as_str().unwrap_or("Attachment").to_string(),
                        url: x["fileUrl"].as_str().unwrap_or_default().to_string(),
                        mime: x["mimeType"].as_str().unwrap_or_default().to_string(),
                        file_id: x["fileId"].as_str().map(String::from),
                        icon: x["iconLink"].as_str().map(String::from),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        planned: v["extendedProperties"]["private"][crate::planner::TAG].as_str() == Some("1"),
    })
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
    b
}

pub fn reminders_json(use_default: bool, list: &[Reminder]) -> Value {
    if use_default {
        json!({ "useDefault": true })
    } else {
        json!({
            "useDefault": false,
            "overrides": list.iter().map(|r| json!({ "method": r.method, "minutes": r.minutes })).collect::<Vec<_>>(),
        })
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
    fn time_json_clears_other_field() {
        let t = crate::model::local_midnight(chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
        let v = time_json(true, &t);
        assert_eq!(v["date"], "2026-12-07");
        assert!(v["dateTime"].is_null());
    }
}
