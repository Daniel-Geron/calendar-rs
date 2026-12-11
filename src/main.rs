#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod api;
mod app;
mod auth;
mod backend;
mod bidi;
mod config;
mod demo;
mod editor;
mod icon;
mod model;
mod notify;
mod notifyui;
mod planner;
mod planui;
mod popup;
mod sound;
mod raster;
mod recur;
mod tasks;
mod taskui;
mod toast;
mod theme;
mod views;

fn main() {
    // `gcal.exe --background`: headless reminder agent (tray icon + Windows notifications).
    // `gcalrs:` links (clicking a notification) just open the app.
    if std::env::args().any(|a| a == "--background") {
        notify::run_agent();
        return;
    }
    if std::env::args().any(|a| a == "--test-notification") {
        notify::test_notification();
        return;
    }
    let demo = std::env::args().any(|a| a == "--demo");
    if !demo && !notify::claim_main_instance() {
        return; // already open; it was brought to the front
    }
    let (rgba, width, height) = icon::rgba(64);
    let viewport = egui::ViewportBuilder::default()
        .with_title("Calendar")
        .with_app_id("gcal-rs")
        .with_inner_size([1240.0, 820.0])
        .with_min_inner_size([640.0, 460.0])
        .with_icon(egui::IconData { rgba, width, height });
    if let Err(e) = backend::run(viewport, app::App::new) {
        eprintln!("{e}");
    }
}
