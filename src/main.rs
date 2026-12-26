#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod api;
mod app;
mod auth;
mod backend;
mod bidi;
mod birthdays;
mod calendars;
mod changes;
mod clockui;
mod config;
mod demo;
mod editor;
mod edits;
mod files;
mod handoff;
mod hebcal;
mod html;
mod icon;
mod importui;
mod ics;
mod inputs;
mod model;
mod notify;
mod notifyui;
mod outside;
mod plangrid;
mod planner;
mod plansave;
#[cfg(test)]
mod plantest;
mod planui;
mod popup;
mod sound;
mod quick;
mod raster;
mod recur;
mod remind;
mod tasks;
mod taskui;
mod toast;
mod tz;
mod theme;
#[cfg(test)]
mod birthdaytest;
#[cfg(test)]
mod uitest;
#[cfg(test)]
mod edittest;
#[cfg(test)]
mod nettest;
#[cfg(test)]
mod tasktest;
#[cfg(test)]
mod viewtest;
mod views;
mod widget;

fn main() {
    // `gcal.exe --background`: headless reminder agent (tray icon + Windows notifications).
    // `gcalrs:` links (clicking a notification) open the app, and maybe an event in it.
    // A `gcalrs:` link can be started by any web page, so when the app was started by one,
    // no other switches count.
    let from_link = std::env::args().skip(1).any(|a| a.to_ascii_lowercase().starts_with("gcalrs:"));
    let flag = |f: &str| !from_link && std::env::args().any(|a| a == f);
    if flag("--background") {
        notify::run_agent();
        return;
    }
    if flag("--test-notification") {
        notify::test_notification();
        return;
    }
    let demo = flag("--demo");
    let wanted = std::env::args().skip(1).find_map(|a| handoff::Wanted::read(&a));
    if !demo && !notify::claim_main_instance() {
        // already open; it was brought to the front
        wanted.iter().for_each(handoff::tell);
        return;
    }
    wanted.into_iter().for_each(handoff::want);
    let (rgba, width, height) = icon::rgba(64);
    let viewport = egui::ViewportBuilder::default()
        .with_title("Calendar")
        .with_app_id("gcal-rs")
        .with_inner_size([1240.0, 820.0])
        .with_min_inner_size([640.0, 460.0])
        .with_icon(egui::IconData { rgba, width, height });
    if let Err(e) = backend::run(viewport, config::Settings::load().window, app::App::new) {
        eprintln!("{e}");
    }
}
