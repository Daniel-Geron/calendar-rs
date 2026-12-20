//! Modern Windows notifications ("toasts") with a snooze picker, Dismiss and Join buttons.
//!
//! An unpackaged app can show toasts once its AppUserModelID is registered under
//! `HKCU\Software\Classes\AppUserModelId`. Snooze and Dismiss are handled by Windows itself
//! (`activationType="system"`), so they work even when the app isn't running.
//! Clicking the toast opens the `gcalrs:` link, which starts the app.

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::HSTRING;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

pub const AUMID: &str = "gcal-rs.Calendar";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn set(key: &str, name: Option<&str>, value: &str) {
    let k = wide(key);
    let n = name.map(wide);
    let v = wide(value);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            k.as_ptr(),
            n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
            REG_SZ,
            v.as_ptr() as *const _,
            (v.len() * 2) as u32,
        );
    }
}

/// Registers the app's notification identity (name + icon) and the `gcalrs:` link.
/// Cheap and idempotent; called whenever the helper starts.
pub fn register() {
    let icon = crate::config::data_dir().join("icon.png");
    let (rgba, w, h) = crate::icon::rgba(128);
    let png = crate::icon::png(&rgba, w, h);
    if std::fs::read(&icon).ok().as_deref() != Some(&png[..]) {
        let _ = std::fs::write(&icon, png); // also replaces the picture from older versions
    }
    let key = format!(r"Software\Classes\AppUserModelId\{AUMID}");
    set(&key, Some("DisplayName"), "Calendar");
    set(&key, Some("IconUri"), &icon.to_string_lossy());
    set(&key, Some("IconBackgroundColor"), "FFFFFFFF");
    if let Ok(exe) = std::env::current_exe() {
        set(r"Software\Classes\gcalrs", None, "URL:Calendar");
        set(r"Software\Classes\gcalrs", Some("URL Protocol"), "");
        set(r"Software\Classes\gcalrs\shell\open\command", None, &format!("\"{}\" \"%1\"", exe.display()));
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

pub struct Toast<'a> {
    pub title: &'a str,
    pub lines: &'a [String],
    /// Video-call link: adds a "Join" button.
    pub join: Option<&'a str>,
    pub sound: bool,
    /// Default snooze choice in minutes.
    pub snooze: u32,
    /// Show the snooze picker (reminders) or just a Dismiss button (info).
    pub reminder: bool,
}

pub fn show(t: &Toast) -> windows::core::Result<()> {
    let mut x = String::new();
    let scenario = if t.reminder { r#" scenario="reminder""# } else { "" };
    x += &format!(r#"<toast{scenario} activationType="protocol" launch="gcalrs:open">"#);
    x += r#"<visual><binding template="ToastGeneric">"#;
    x += &format!("<text>{}</text>", esc(t.title));
    for l in t.lines.iter().take(2) {
        x += &format!("<text>{}</text>", esc(l));
    }
    x += "</binding></visual><actions>";
    if t.reminder {
        // Windows allows at most 5 choices in a selection box: a spread from 1 minute to an
        // hour, with the default snooze swapped in for the closest one if it isn't there
        let mut choices = vec![1u32, 5, 10, 30, 60];
        if !choices.contains(&t.snooze) {
            if let Some(i) = (0..choices.len()).min_by_key(|&i| choices[i].abs_diff(t.snooze)) {
                choices[i] = t.snooze;
            }
            choices.sort_unstable();
        }
        let def = choices.iter().copied().min_by_key(|c| c.abs_diff(t.snooze)).unwrap_or(5);
        x += &format!(r#"<input id="snoozeTime" type="selection" defaultInput="{def}">"#);
        for &c in &choices {
            x += &format!(r#"<selection id="{c}" content="{}"/>"#, crate::config::snooze_name(c));
        }
        x += "</input>";
        x += r#"<action activationType="system" arguments="snooze" hint-inputId="snoozeTime" content=""/>"#;
    }
    if let Some(j) = t.join.filter(|j| crate::model::is_web_link(j)) {
        x += &format!(r#"<action activationType="protocol" arguments="{}" content="Join"/>"#, esc(j));
    }
    x += r#"<action activationType="system" arguments="dismiss" content=""/>"#;
    x += "</actions>";
    if !t.sound {
        x += r#"<audio silent="true"/>"#;
    } else if t.reminder {
        x += r#"<audio src="ms-winsoundevent:Notification.Reminder"/>"#;
    }
    x += "</toast>";

    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(x))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&toast)
}
