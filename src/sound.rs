//! Reminder sounds: Windows' built-in sounds or the user's own WAV/MP3 file, at a chosen
//! volume, optionally repeating. Uses MCI (winmm), so no audio library is needed.

use crate::config::{NotifySound, Settings};
use std::path::PathBuf;
use windows_sys::Win32::Media::Multimedia::mciSendStringW;

const ALIAS: &str = "gcalrs_sound";

fn mci(cmd: &str) -> bool {
    let w: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
    unsafe { mciSendStringW(w.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut()) == 0 }
}

fn mci_query(cmd: &str) -> String {
    let w: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 64];
    unsafe { mciSendStringW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut()) };
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn media(name: &str) -> PathBuf {
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    win.join("Media").join(name)
}

/// The file a sound setting plays.
pub fn file_for(kind: NotifySound, custom: &str) -> PathBuf {
    if kind == NotifySound::Custom {
        let p = PathBuf::from(custom.trim().trim_matches('"'));
        if p.is_file() {
            return p;
        }
    }
    media(kind.media_file().unwrap_or("Windows Notify Calendar.wav"))
}

/// Plays the sound from the settings. `repeat` loops it until [`stop`].
pub fn play(settings: &Settings, repeat: bool) {
    play_file(&file_for(settings.notify_sound_kind, &settings.notify_sound_file), settings.notify_volume, repeat);
}

pub fn play_file(path: &std::path::Path, volume: u32, repeat: bool) {
    if cfg!(test) {
        return;
    }
    stop();
    let p = path.to_string_lossy().replace('"', "");
    if !mci(&format!("open \"{p}\" type mpegvideo alias {ALIAS}")) {
        return;
    }
    mci(&format!("setaudio {ALIAS} volume to {}", volume.min(100) * 10));
    mci(&format!("play {ALIAS}{}", if repeat { " repeat" } else { "" }));
}

pub fn stop() {
    mci(&format!("stop {ALIAS}"));
    mci(&format!("close {ALIAS}"));
}

pub fn playing() -> bool {
    mci_query(&format!("status {ALIAS} mode")) == "playing"
}
