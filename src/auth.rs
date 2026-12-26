//! Google OAuth 2.0 for installed apps: system browser + loopback redirect + PKCE.
//! No embedded browser. The refresh token is kept in Windows Credential Manager.

use crate::api::NO_CONNECTION;
use crate::config::ClientCreds;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(test))]
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
#[cfg(not(test))]
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
#[cfg(not(test))]
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
#[cfg(test)]
use crate::nettest::{AUTH_URL, REVOKE_URL, TOKEN_URL};
/// Calendar, Tasks, and Drive files this app creates (for uploading attachments).
const SCOPE: &str = "https://www.googleapis.com/auth/calendar https://www.googleapis.com/auth/tasks https://www.googleapis.com/auth/drive.file";
const KEYRING_SERVICE: &str = "gcal-rs";
const KEYRING_USER: &str = "google-refresh-token";

/// Error text used when the refresh token is no longer valid; the UI returns to the sign-in screen.
pub const REAUTH: &str = "Your Google sign-in has expired. Please sign in again.";

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent("gcal-rs")
            .build()
            .into()
    })
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_b64(n: usize) -> String {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).expect("OS random number generator unavailable");
    b64(&v)
}

/// Percent-encode everything except RFC 3986 unreserved characters.
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn dec(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn stored_refresh_token() -> Option<String> {
    if cfg!(test) {
        return None; // (tests stay away from the real one)
    }
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .ok()?
        .get_password()
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn store_refresh_token(token: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .and_then(|e| e.set_password(token))
        .map_err(|e| format!("Windows didn't keep your sign-in ({e}). Until it does, you have to sign in every time, and there are no notifications."))
}

pub fn clear_refresh_token() {
    if cfg!(test) {
        return;
    }
    if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        let _ = e.delete_credential();
    }
}

pub struct Grant {
    pub refresh: String,
    pub access: String,
    pub expires_in: u64,
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Signed in</title>\
<body style=\"font-family:Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;height:90vh;color:#3c4043\">\
<div style=\"text-align:center\"><h2 style=\"font-weight:500\">You're signed in</h2><p>You can close this tab and return to the Calendar app.</p></div>";

const FAIL_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Sign-in failed</title>\
<body style=\"font-family:Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;height:90vh;color:#3c4043\">\
<div style=\"text-align:center\"><h2 style=\"font-weight:500\">Sign-in didn't complete</h2><p>Return to the Calendar app and try again.</p></div>";

/// Runs the full interactive sign-in. Blocks until the browser redirects back, the user
/// cancels, or 10 minutes pass. Call from a background thread.
pub fn sign_in(client: &ClientCreds, cancel: &AtomicBool) -> Result<Grant, String> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("Couldn't open a port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");

    let verifier = random_b64(48);
    let challenge = b64(&Sha256::digest(verifier.as_bytes()));
    let state = random_b64(16);

    let url = format!(
        "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}\
         &code_challenge_method=S256&state={}&access_type=offline&prompt=consent&include_granted_scopes=true",
        enc(&client.id),
        enc(&redirect),
        enc(SCOPE),
        challenge,
        state
    );
    if !crate::outside::open(&url) {
        return Err("Couldn't open your browser.".into());
    }

    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Sign-in cancelled.".into());
        }
        if Instant::now() > deadline {
            return Err("Sign-in timed out.".into());
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = vec![0u8; 16 * 1024];
        let mut n = 0;
        while n < buf.len() {
            match stream.read(&mut buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => {
                    n += k;
                    if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let target = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("");
        let query = target.split_once('?').map(|x| x.1).unwrap_or("");
        let params: HashMap<String, String> = query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (dec(k), dec(v)))
            .collect();

        if !params.contains_key("code") && !params.contains_key("error") {
            // favicon or a stray request
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let ok = params.get("state") == Some(&state) && params.contains_key("code");
        let page = if ok { DONE_PAGE } else { FAIL_PAGE };
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            )
            .as_bytes(),
        );
        let _ = stream.flush();

        if let Some(err) = params.get("error") {
            return Err(if err == "access_denied" {
                "Access was denied in the browser.".into()
            } else {
                format!("Google returned an error: {err}")
            });
        }
        if params.get("state") != Some(&state) {
            return Err("Sign-in response did not match (state mismatch). Try again.".into());
        }
        let code = &params["code"];
        return exchange_code(client, code, &verifier, &redirect);
    }
}

#[derive(serde::Deserialize)]
struct TokenResp {
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn post_token(form: &[(&str, &str)]) -> Result<TokenResp, String> {
    let mut resp = agent()
        .post(format!("{TOKEN_URL}"))
        .send_form(form.iter().copied())
        .map_err(|e| format!("{NO_CONNECTION}: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("{NO_CONNECTION}: {e}"))?;
    if status >= 500 {
        return Err(format!("{NO_CONNECTION}: Google's sign-in is busy ({status})")); // (tried again later)
    }
    serde_json::from_str(&body).map_err(|_| format!("Unexpected response from Google: {}", body.chars().take(120).collect::<String>()))
}

fn exchange_code(
    client: &ClientCreds,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<Grant, String> {
    let r = post_token(&[
        ("code", code),
        ("client_id", &client.id),
        ("client_secret", &client.secret),
        ("redirect_uri", redirect),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ])?;
    if let Some(e) = r.error {
        return Err(format!(
            "Token exchange failed: {e} {}",
            r.error_description.unwrap_or_default()
        ));
    }
    let refresh = r
        .refresh_token
        .ok_or("Google did not return a refresh token. Remove the app's access at myaccount.google.com/permissions and try again.")?;
    Ok(Grant {
        refresh,
        access: r.access_token.ok_or("No access token in response")?,
        expires_in: r.expires_in.unwrap_or(3600),
    })
}

/// Returns (access_token, expires_in_secs).
pub fn refresh_access(client: &ClientCreds, refresh: &str) -> Result<(String, u64), String> {
    let r = post_token(&[
        ("client_id", &client.id),
        ("client_secret", &client.secret),
        ("refresh_token", refresh),
        ("grant_type", "refresh_token"),
    ])?;
    if let Some(e) = r.error {
        if e == "invalid_grant" || e == "unauthorized_client" || e == "invalid_client" {
            return Err(REAUTH.into());
        }
        return Err(format!(
            "Token refresh failed: {e} {}",
            r.error_description.unwrap_or_default()
        ));
    }
    Ok((
        r.access_token.ok_or("No access token in response")?,
        r.expires_in.unwrap_or(3600),
    ))
}

/// Best-effort revoke on sign-out.
pub fn revoke(token: &str) {
    // (nobody hears if it doesn't get there)
    for wait in [1, 5, 0] {
        if agent().post(format!("{REVOKE_URL}")).send_form([("token", token)]).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_secs(if cfg!(test) { 0 } else { wait }));
    }
}
