//! Runs the whole app with its demo data but without a window, for tests: feeds it clicks and
//! typing, finds things by the text on screen, times frames and can save pictures.
//!
//! `GCAL_UI_SHOTS=<folder>` makes `Rig::shot` write PNGs there, and `GCAL_UI_SCALE=1.5` the way they
//! look on a screen with that scaling. Nothing touches the real settings or a Google account (see
//! `config::data_dir` and `config::demo`).

use crate::app::{App, Msg};
use crate::backend::App as _;
use crate::raster::{self, Canvas, Target, Textures};
use egui::epaint::{ClippedShape, Shape};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2, pos2, vec2};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// How long the parts of one frame took.
#[derive(Clone, Copy, Default)]
pub struct Times {
    pub ui: Duration,
    pub tess: Duration,
    pub raster: Duration,
    /// How much of the picture was drawn again.
    pub pixels: usize,
}

pub struct Rig {
    pub ctx: egui::Context,
    pub app: App,
    pub size: Vec2,
    scale: f32,
    pub mouse: Pos2,
    pub mods: Modifiers,
    time: f64,
    events: Vec<Event>,
    textures: Textures,
    shapes: Vec<ClippedShape>,
    buf: Vec<u32>,
    canvas: Canvas,
    redraw: bool,
    /// Compare every painted frame with one drawn the plain way.
    pub check: bool,
    pub cursor: egui::CursorIcon,
    /// How many frames to wait after a click or a key.
    pub wait: usize,
    /// In how many seconds the app wants another frame.
    pub again: f64,
    /// Seconds from one frame to the next.
    pub pace: f64,
    /// Another window is in front.
    pub elsewhere: bool,
    /// Files that are dragged over the window, and those that are dropped on it in the next frame.
    pub over: Vec<PathBuf>,
    pub dropped: Vec<PathBuf>,
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// It's 9:00, if a test doesn't say what time it is: what the calendar shows first, and the time
/// of something new, depend on it.
pub fn in_the_morning() {
    use crate::model::{NOW, right_now};
    if NOW.get().is_none() {
        NOW.set(right_now().date_naive().and_hms_opt(9, 0, 0));
    }
}

impl Rig {
    pub fn new(w: f32, h: f32, dark: bool) -> Rig {
        Rig::scaled(w, h, dark, std::env::var("GCAL_UI_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0))
    }

    /// `w` and `h` in points, on a screen with this scaling.
    pub fn scaled(w: f32, h: f32, dark: bool, scale: f32) -> Rig {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|s| s.animation_time = crate::anim::DUR);
        ctx.tessellation_options_mut(|o| o.prerasterized_discs = false);
        let app = App::new(&ctx);
        crate::app::apply_theme(&ctx, if dark { crate::config::ThemePref::Dark } else { crate::config::ThemePref::Light });
        let mut r = Rig {
            ctx,
            app,
            size: vec2(w, h),
            scale,
            mouse: pos2(1.0, 1.0),
            mods: Modifiers::NONE,
            time: 0.0,
            events: vec![],
            textures: Textures::default(),
            shapes: vec![],
            buf: vec![],
            canvas: Canvas::default(),
            redraw: true,
            check: false,
            cursor: egui::CursorIcon::Default,
            wait: 16,
            again: 0.0,
            pace: 1.0 / 60.0,
            elsewhere: false,
            over: vec![],
            dropped: vec![],
        };
        r.settle();
        r
    }

    /// Pretends that a change to a calendar is on its way to Google. Send the answer when it's
    /// there.
    pub fn on_its_way(&mut self, cal: &str) -> mpsc::Sender<Msg> {
        let (say, hear) = mpsc::channel();
        let hear = Mutex::new(hear);
        let (tx, ctx) = (self.app.tx.clone(), self.ctx.clone());
        self.app.changes.add(vec![cal.into()], &tx, &ctx, Box::new(move || hear.lock().unwrap().recv().unwrap_or(Msg::Panicked)));
        say
    }

    /// Goes on until no change is on its way any more.
    pub fn arrived(&mut self) {
        let from = Instant::now();
        while self.app.changes.count() > 0 {
            assert!(from.elapsed() < Duration::from_secs(20), "no answer");
            std::thread::sleep(Duration::from_millis(1));
            self.frames(1);
        }
        self.frames(3);
    }

    /// One frame (usually 1/60 s later). `paint`: also draw it, as the real window would.
    pub fn frame(&mut self, paint: bool) -> Times {
        self.time += self.pace;
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            focused: !self.elsewhere,
            max_texture_side: Some(8192),
            events: std::mem::take(&mut self.events),
            hovered_files: self.over.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect(),
            dropped_files: self.dropped.drain(..).map(|p| Arc::new(Dropped(p)) as egui::DroppedFileHandle).collect(),
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(self.scale);
        let mut t = Times::default();
        let t0 = Instant::now();
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx());
            app.ui(ui);
        });
        t.ui = t0.elapsed();
        self.again = out.viewport_output.values().map(|v| v.repaint_delay.as_secs_f64()).fold(f64::INFINITY, f64::min);
        self.cursor = out.platform_output.cursor_icon;
        for (id, d) in &out.textures_delta.set {
            self.redraw |= d.iter().any(|d| d.pos.is_none());
            d.iter().for_each(|d| self.textures.set(*id, d));
        }
        self.shapes = std::mem::take(&mut out.shapes);
        if paint {
            let t0 = Instant::now();
            let prims = self.ctx.tessellate(self.shapes.clone(), out.pixels_per_point);
            t.tess = t0.elapsed();
            let (w, h) = self.pixels();
            let all = self.buf.len() != w * h || std::mem::take(&mut self.redraw);
            self.buf.resize(w * h, 0);
            let t0 = Instant::now();
            if let Some(area) = self.canvas.changed(&prims, out.pixels_per_point, w, h, all) {
                t.pixels = (area[2] - area[0]) * (area[3] - area[1]);
                raster::paint(&mut Target { buf: &mut self.buf, w, h }, &self.textures, &prims, out.pixels_per_point, 0, area);
            }
            t.raster = t0.elapsed();
            if self.check {
                let mut plain = vec![0; w * h];
                raster::paint_plain(&mut Target { buf: &mut plain, w, h }, &self.textures, &prims, out.pixels_per_point, 0);
                if let Some(i) = self.buf.iter().zip(&plain).position(|(a, b)| a != b) {
                    let n = self.buf.iter().zip(&plain).filter(|(a, b)| a != b).count();
                    let mut again = vec![0; w * h];
                    raster::paint(&mut Target { buf: &mut again, w, h }, &self.textures, &prims, out.pixels_per_point, 0, [0, 0, w, h]);
                    let why = if again == plain { "a change was missed" } else { "it is drawn differently" };
                    panic!("{n} pixels are wrong, the first at {},{}: {:06x} instead of {:06x} ({why})", i % w, i / w, self.buf[i], plain[i]);
                }
            }
        }
        for id in &out.textures_delta.free {
            self.textures.free(*id);
        }
        out.textures_delta.clear();
        t
    }

    /// The window's size in pixels.
    fn pixels(&self) -> (usize, usize) {
        ((self.size.x * self.scale).round() as usize, (self.size.y * self.scale).round() as usize)
    }

    pub fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.frame(false);
        }
    }

    /// Runs until fades and slides are over.
    pub fn settle(&mut self) {
        self.frames(self.wait);
    }

    /// Draws for as long as the app asks for it, like the real window. After that nothing may
    /// change by itself: it would only be seen when the mouse moves.
    #[track_caller]
    pub fn rest(&mut self, about: &str) {
        let mut n = 0;
        while n == 0 || self.again < 0.2 {
            self.frame(false);
            n += 1;
            assert!(n < 1000, "{about}\nit never stops drawing");
        }
        // (a tooltip comes when it said, though)
        let before = self.texts();
        self.frames(((self.again / self.pace) as usize).min(9) - 1);
        let after = self.texts();
        if let Some((a, b)) = before.iter().zip(&after).find(|(a, b)| a != b) {
            panic!("{about}\nstill moving: {a:?}, then {b:?}");
        }
        assert_eq!(before.len(), after.len(), "{about}\nsomething came or went");
    }

    // ---------------------------------------------------------------- input

    pub fn move_to(&mut self, p: Pos2) {
        self.mouse = p;
        self.events.push(Event::PointerMoved(p));
        self.frame(false);
    }

    fn button(&mut self, button: PointerButton, pressed: bool) {
        self.events.push(Event::PointerButton { pos: self.mouse, button, pressed, modifiers: self.mods });
        self.frame(false);
    }

    pub fn click_at(&mut self, p: Pos2) {
        self.move_to(p);
        self.button(PointerButton::Primary, true);
        self.button(PointerButton::Primary, false);
        self.settle();
    }

    /// The buttons at the side of the mouse.
    pub fn side_button(&mut self, back: bool) {
        let b = if back { PointerButton::Extra1 } else { PointerButton::Extra2 };
        self.button(b, true);
        self.button(b, false);
        self.settle();
    }

    pub fn right_click_at(&mut self, p: Pos2) {
        self.move_to(p);
        self.button(PointerButton::Secondary, true);
        self.button(PointerButton::Secondary, false);
        self.settle();
    }

    /// Presses at `a`, moves to `b` in a few steps and lets go.
    pub fn drag(&mut self, a: Pos2, b: Pos2) {
        self.drag_hold(a, b);
        self.release();
    }

    /// The first half of a drag: the button is still down at `b`.
    pub fn drag_hold(&mut self, a: Pos2, b: Pos2) {
        self.move_to(a);
        self.button(PointerButton::Primary, true);
        for k in 1..=8 {
            self.move_to(a + (b - a) * (k as f32 / 8.0));
        }
        self.frames(2);
    }

    pub fn release(&mut self) {
        self.button(PointerButton::Primary, false);
        self.settle();
    }

    pub fn wheel(&mut self, dy: f32) {
        self.push_wheel(dy);
        self.settle();
    }

    pub fn key(&mut self, key: Key) {
        self.push_key(key);
        self.settle();
    }

    /// A key as it arrives with a Hebrew keyboard: what it types there, and what it is on an
    /// English one.
    pub fn hebrew_key(&mut self, key: Key, place: Key) {
        self.events.push(Event::Key { key, physical_key: Some(place), pressed: true, repeat: false, modifiers: self.mods });
        self.settle();
    }

    pub fn ctrl(&mut self, key: Key) {
        self.hold(Modifiers { ctrl: true, command: true, ..Modifiers::NONE });
        self.key(key);
        self.hold(Modifiers::NONE);
    }

    /// Ctrl, Shift or Alt go down (or up again).
    pub fn hold(&mut self, mods: Modifiers) {
        self.mods = mods;
        self.events.push(Event::ModifiersChanged(mods));
    }

    // (these only take effect with the next frame)
    pub fn push_key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: self.mods });
        }
    }
    pub fn push_move(&mut self, p: Pos2) {
        self.mouse = p;
        self.events.push(Event::PointerMoved(p));
    }
    pub fn push_text(&mut self, text: &str) {
        self.events.push(Event::Text(text.to_string()));
    }
    /// Two fingers sideways on a touchpad.
    pub fn swipe(&mut self, dx: f32) {
        self.push_scroll(vec2(dx, 0.0));
        self.settle();
    }
    pub fn push_wheel(&mut self, dy: f32) {
        self.push_scroll(vec2(0.0, dy));
    }
    fn push_scroll(&mut self, delta: egui::Vec2) {
        self.events.push(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: self.mods,
        });
    }

    pub fn typing(&mut self, text: &str) {
        self.push_text(text);
        self.settle();
    }

    // ---------------------------------------------------------------- what's on screen

    /// Every piece of text on screen with its place, bottom layer first.
    pub fn texts(&self) -> Vec<(String, Rect)> {
        fn walk(s: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
            match s {
                Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
                Shape::Text(t) => {
                    let r = t.galley.rect.translate(t.pos.to_vec2());
                    if clip.intersects(r) && t.opacity_factor > 0.0 {
                        // (without the marks around a Hebrew name, see `bidi::isolate`)
                        out.push((t.galley.job.text.replace(['\u{2066}', '\u{2068}', '\u{2069}'], ""), r));
                    }
                }
                _ => {}
            }
        }
        let mut out = vec![];
        self.shapes.iter().for_each(|c| walk(&c.shape, c.clip_rect, &mut out));
        out
    }

    /// Places of the texts equal to `text`, topmost layer last.
    pub fn all(&self, text: &str) -> Vec<Rect> {
        self.texts().into_iter().filter(|(t, _)| t == text).map(|(_, r)| r).collect()
    }

    pub fn has(&self, text: &str) -> bool {
        self.texts().iter().any(|(t, _)| t.contains(text))
    }

    /// The topmost text equal to `text` (or, failing that, containing it).
    #[track_caller]
    pub fn find(&self, text: &str) -> Rect {
        let all = self.texts();
        let hit = all.iter().rev().find(|(t, _)| t == text).or_else(|| all.iter().rev().find(|(t, _)| t.contains(text)));
        match hit {
            Some((_, r)) => *r,
            None => panic!("no text {text:?} on screen; there is: {:?}", all.iter().map(|x| x.0.as_str()).collect::<Vec<_>>()),
        }
    }

    #[track_caller]
    pub fn click(&mut self, text: &str) {
        let p = self.find(text).center();
        self.click_at(p);
    }

    // ---------------------------------------------------------------- pictures and timing

    /// Saves the window as `<GCAL_UI_SHOTS>/<name>.png` (does nothing without that variable).
    pub fn shot(&mut self, name: &str) {
        let Ok(dir) = std::env::var("GCAL_UI_SHOTS") else { return };
        self.frame(true);
        let (w, h) = self.pixels();
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), png(&self.buf, w, h)).unwrap();
    }

    /// Average time of a frame while the mouse moves from `a` to `b`.
    pub fn speed(&mut self, name: &str, a: Pos2, b: Pos2) -> Times {
        self.speed_of(name, a, b, false)
    }

    /// `all`: as if the whole picture changed every time (scrolling, opening a dialog).
    pub fn speed_of(&mut self, name: &str, a: Pos2, b: Pos2, all: bool) -> Times {
        const N: usize = 60;
        self.move_to(a);
        self.settle();
        let mut frames = vec![];
        for k in 0..N {
            self.mouse = a + (b - a) * (k as f32 / N as f32);
            self.events.push(Event::PointerMoved(self.mouse));
            self.redraw |= all;
            frames.push(self.frame(true));
        }
        let avg = |f: fn(&Times) -> Duration| frames.iter().map(f).sum::<Duration>() / N as u32;
        let t = Times { ui: avg(|t| t.ui), tess: avg(|t| t.tess), raster: avg(|t| t.raster), pixels: frames.iter().map(|t| t.pixels).sum::<usize>() / N };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let mut total: Vec<f64> = frames.iter().map(|t| ms(t.ui + t.tess + t.raster)).collect();
        total.sort_by(f64::total_cmp);
        println!(
            "{:>9} {name:<34} ui {:6.2}  tess {:5.2}  raster {:6.2}  = {:6.2} ms   (slowest {:6.2})",
            format!("{}x{}", self.size.x, self.size.y),
            ms(t.ui),
            ms(t.tess),
            ms(t.raster),
            ms(t.ui + t.tess + t.raster),
            total[N - 1]
        );
        t
    }
}

/// An uncompressed PNG.
pub fn png(px: &[u32], w: usize, h: usize) -> Vec<u8> {
    fn crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |mut c, b| {
            c ^= *b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            c
        })
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend(data);
        out.extend(&body);
        out.extend(crc(&body).to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    for row in px.chunks_exact(w) {
        raw.push(0);
        row.iter().for_each(|p| raw.extend([(p >> 16) as u8, (p >> 8) as u8, *p as u8]));
    }
    let (mut a, mut b) = (1u32, 0u32);
    for x in &raw {
        a = (a + *x as u32) % 65521;
        b = (b + a) % 65521;
    }
    let mut z = vec![0x78, 0x01];
    let n = raw.len().div_ceil(65535);
    for (i, c) in raw.chunks(65535).enumerate() {
        z.push((i + 1 == n) as u8);
        z.extend((c.len() as u16).to_le_bytes());
        z.extend((!(c.len() as u16)).to_le_bytes());
        z.extend(c);
    }
    z.extend((b << 16 | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = vec![];
    head.extend((w as u32).to_be_bytes());
    head.extend((h as u32).to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &head);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// The quick rasterizer must draw exactly what the plain one does, also when it only redraws
/// what changed. (`paint_plain` is slow, so the window is small.)
fn same_picture(w: f32, h: f32, dark: bool, scale: f32) {
    let mut r = Rig::scaled(w, h, dark, scale);
    r.check = true;
    let mut seen = 0;
    let mut look = |r: &mut Rig| {
        for _ in 0..4 {
            seen += r.frame(true).pixels;
        }
    };
    look(&mut r);
    for p in [pos2(60.0, 60.0), pos2(w / 2.0, h / 2.0), pos2(w / 2.0 + 90.0, h / 2.0 + 60.0), pos2(w - 60.0, 30.0)] {
        r.move_to(p);
        look(&mut r);
        r.frames(40); // tooltips
        look(&mut r);
    }
    r.wheel(-120.0);
    look(&mut r);
    r.key(Key::M);
    look(&mut r);
    r.app.open_planner();
    look(&mut r); // while it fades in
    r.settle();
    look(&mut r);
    r.key(Key::Escape);
    look(&mut r);
    assert!(seen > 0);
}

#[test]
fn quick_drawing_is_exact() {
    same_picture(660.0, 470.0, true, 1.0);
}

#[test]
#[ignore]
fn quick_drawing_is_exact_everywhere() {
    for (dark, scale) in [(true, 1.0), (false, 1.0), (true, 1.25), (false, 1.5), (true, 1.75), (false, 2.0)] {
        println!("dark {dark}, scale {scale}");
        same_picture(1100.0, 720.0, dark, scale);
    }
}

/// "Speedy meetings" in the settings makes new events end a bit early.
#[test]
fn speedy_meetings() {
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    r.app.buckets.clear();
    let len = |r: &mut Rig| {
        r.click_at(pos2(900.0, 700.0)); // an empty time in the week
        let ed = &r.app.quick.as_ref().expect("a new event").ed;
        let m = (ed.ed - ed.sd).num_minutes() + ed.em as i64 - ed.sm as i64;
        r.key(Key::Escape);
        assert!(r.app.quick.is_none());
        m
    };
    assert_eq!(len(&mut r), 60);
    r.key(Key::S);
    r.click("Speedy meetings");
    r.key(Key::Escape);
    assert!(r.app.settings.speedy && r.app.modal.is_none());
    assert_eq!(len(&mut r), 50);
    r.app.settings.default_duration = 30;
    assert_eq!(len(&mut r), 25);
    r.app.settings.speedy = false;
    assert_eq!(len(&mut r), 30);
}

/// An event with guests offers a mail to the others.
#[test]
fn email_guests() {
    use crate::model::Attendee;
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    let ev = r.app.buckets.values().flatten().find(|e| e.title.starts_with("1:1")).unwrap().clone();
    r.app.popup = Some(crate::app::Popup { key: ev.key(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0 });
    r.settle();
    assert!(r.has("Email guests"));
    assert_eq!(crate::app::mail_to_guests(&ev).unwrap().0, "mailto:sam@example.com?subject=1%3A1%20with%20Sam");
    // an address can't add fields to the mail
    let mut bad = ev.clone();
    bad.attendees = vec![Attendee { email: "a@b.c?bcc=x@y.z&body=hi".into(), ..Default::default() }, Attendee { email: "room@resource.calendar.google.com".into(), ..Default::default() }];
    assert_eq!(crate::app::mail_to_guests(&bad).unwrap().0, "mailto:a@b.c%3Fbcc%3Dx@y.z%26body%3Dhi?subject=1%3A1%20with%20Sam");
    // nobody else in it: no link
    let alone = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    assert!(crate::app::mail_to_guests(&alone).is_none());
    r.app.popup = Some(crate::app::Popup { key: alone.key(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0 });
    r.settle();
    assert!(r.has("Gym") && !r.has("Email guests"));
}

/// What's imported is on the screen after that.
#[test]
fn imported_events_show_up() {
    use crate::config::View;
    let mut r = Rig::new(1250.0, 820.0, true);
    let today = r.app.today;
    let day = |n: i64| today + chrono::Duration::days(n);
    let event = |n: i64, more: &str| {
        let d = day(n).format("%Y%m%d");
        format!("BEGIN:VEVENT\nUID:u{n}\nSUMMARY:Party {n}.\nDTSTART:{d}T100000Z\nDTEND:{d}T110000Z\n{more}END:VEVENT\n")
    };
    let whole = |a: i64, b: i64| format!("BEGIN:VEVENT\nUID:w{a}\nSUMMARY:Trip\nDTSTART;VALUE=DATE:{}\nDTEND;VALUE=DATE:{}\nEND:VEVENT\n", day(a).format("%Y%m%d"), day(b).format("%Y%m%d"));
    let mut import = |events: &[String]| {
        r.app.settings.view = View::Day;
        r.app.go_to(today);
        let file = format!("BEGIN:VCALENDAR\n{}END:VCALENDAR\n", events.concat());
        let cal = r.app.default_cal().unwrap();
        r.app.import_items(crate::ics::parse(file.as_bytes()).items, cal);
        r.settle();
        assert!(r.app.toast.as_ref().is_some_and(|t| t.msg.starts_with("Imported")));
        (r.app.cursor - today).num_days()
    };
    // the first one that's still to come; the last one if all are over
    assert_eq!(import(&[event(-300, ""), event(40, ""), event(90, "")]), 40);
    assert_eq!(import(&[event(-300, ""), event(-20, "")]), -20);
    // some are on the screen already (or go on until then)
    assert_eq!(import(&[event(0, ""), event(40, "")]), 0);
    assert_eq!(import(&[event(-70, "RRULE:FREQ=WEEKLY\n"), event(40, "")]), 0);
    assert_eq!(import(&[whole(-2, 1), event(40, "")]), 0);
    assert_eq!(import(&[whole(-2, 0), event(40, "")]), 40);
    assert!(r.has("Party 40."));
}

/// The window isn't closed with something typed in it, unless it's closed again.
#[test]
fn closing_with_a_draft() {
    use crate::backend::App as _;
    crate::model::NOW.set(chrono::Local::now().date_naive().and_hms_opt(8, 0, 0));
    let mut r = Rig::new(1250.0, 820.0, true);
    let closes = |r: &mut Rig| {
        r.app.toast = None;
        let ok = r.app.may_close();
        assert_eq!(ok, r.app.toast.is_none());
        (ok, r.app.toast.take().map(|t| t.msg.split('.').next().unwrap().to_string()).unwrap_or_default())
    };
    let fine = (true, String::new());
    let not = |text: &str| (false, text.to_string());
    assert_eq!(closes(&mut r), fine);
    // a card that's empty, and one that isn't
    r.key(Key::C);
    assert_eq!(closes(&mut r), fine);
    r.typing("Lunch");
    assert_eq!([closes(&mut r), closes(&mut r)], [not("This event isn't saved yet"), fine.clone()]);
    // the same draft in the editor
    r.click("More options");
    r.click("Task");
    assert_eq!(closes(&mut r), fine);
    r.click("Cancel");
    // another one
    r.key(Key::C);
    r.typing("Buy milk");
    r.click("Task");
    assert_eq!([closes(&mut r), closes(&mut r)], [not("This task isn't saved yet"), fine.clone()]);
    r.key(Key::Enter);
    assert_eq!(closes(&mut r), fine);
    // an event that's there already
    let ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    r.app.open_edit(&ev);
    r.settle();
    assert_eq!(closes(&mut r), fine);
    r.typing(" and swimming");
    assert_eq!([closes(&mut r), closes(&mut r)], [not("Your changes to this event aren't saved yet"), fine.clone()]);
    r.click("Cancel");
    // a plan, once it's changed by hand
    r.app.open_planner();
    r.settle();
    assert_eq!(closes(&mut r), fine);
    r.app.planner.as_mut().unwrap().apply(crate::planui::Do::Keep(0));
    r.settle();
    assert!(!r.app.may_close());
    r.frames(20);
    assert!(r.has("This plan isn't in your calendar yet."));
    r.shot("x-closing-plan");
    assert_eq!(closes(&mut r), fine);
    r.ctrl(Key::Enter);
    r.app.toast = None;
    assert_eq!(closes(&mut r), fine);
}

/// The card of an event or a task is beside it and shows all of it, wherever that is. Only what's
/// too much for the window is scrolled.
#[test]
fn cards_have_room() {
    let mut r = Rig::new(1250.0, 860.0, true);
    r.app.toast = None;
    let find = |r: &Rig, title: &str| r.app.events_between(r.app.today, r.app.today + chrono::Duration::days(7)).into_iter().find(|e| e.title.starts_with(title)).unwrap();
    let (meeting, task) = (find(&r, "1:1"), find(&r, "Call the bank"));
    let open = |r: &mut Rig, key: &crate::model::EvKey, p: Pos2, card: &'static str| {
        let anchor = Rect::from_min_size(p, vec2(113.0, 20.0));
        r.app.popup = Some(crate::app::Popup { key: key.clone(), anchor, opened: 0 });
        r.settle();
        let at = r.ctx.memory(|m| m.area_rect(egui::Id::unique(card))).unwrap();
        let room = Rect::from_min_size(Pos2::ZERO, r.size).shrink(9.0);
        assert!(room.contains_rect(at), "{p:?}: {at:?}");
        assert!(!at.intersects(anchor), "{p:?}: {at:?}");
        at
    };
    let shows = |r: &Rig, at: Rect, text: &str| r.texts().iter().any(|(t, p)| t.contains(text) && at.contains_rect(*p));
    for p in [pos2(300.0, 60.0), pos2(700.0, 520.0), pos2(1100.0, 830.0), pos2(330.0, 800.0)] {
        let at = open(&mut r, &meeting.key(), p, "event_popup");
        assert!(at.height() > 440.0 && shows(&r, at, "1:1 with Sam") && shows(&r, at, "docs.google.com") && shows(&r, at, "Work"), "{p:?}: {at:?}");
        let at = open(&mut r, &task.key(), p, "task_popup");
        assert!(shows(&r, at, "Call the bank") && shows(&r, at, "Mark completed"), "{p:?}: {at:?}");
    }
    // as many notes as fit, and the rest of the card below them
    let long = r.app.buckets.values_mut().flatten().filter(|e| e.key() == meeting.key());
    long.for_each(|e| e.description = (0..80).map(|i| format!("Line {i}\n")).collect());
    let at = open(&mut r, &meeting.key(), pos2(700.0, 520.0), "event_popup");
    r.shot("x-card-long");
    assert!(shows(&r, at, "Work") && at.height() > 700.0, "{at:?}");
    // in a small window there's no room beside it, but some of it can still be seen
    let mut r = Rig::new(700.0, 560.0, true);
    for x in [160.0, 200.0, 400.0, 450.0] {
        let anchor = Rect::from_min_size(pos2(x, 200.0), vec2(113.0, 60.0));
        r.app.popup = Some(crate::app::Popup { key: meeting.key(), anchor, opened: 0 });
        r.settle();
        let at = r.ctx.memory(|m| m.area_rect(egui::Id::unique("event_popup"))).unwrap();
        assert!(Rect::from_min_size(Pos2::ZERO, r.size).shrink(9.0).contains_rect(at) && at.intersect(anchor).width() < 70.0, "{x}: {at:?}");
    }
}

/// Any mix of notifications for any event.
#[test]
fn notifications_of_an_event() {
    use crate::model::Event as Ev;
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    let ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    let key = ev.key();
    let has = |e: &Ev| (e.use_default_reminders, e.reminders.iter().map(|r| (r.method.clone(), r.minutes)).collect::<Vec<_>>(), e.notify_end);
    let popup = |v: &[i64]| v.iter().map(|m| ("popup".to_string(), *m)).collect::<Vec<_>>();
    // opens the editor, clicks these and saves
    let change = |r: &mut Rig, clicks: &[&str]| {
        let ev = r.app.find_event(&key).unwrap();
        r.app.open_edit(&ev);
        r.settle();
        r.app.toast = None; // (it has a close button, too)
        clicks.iter().for_each(|c| r.click(c));
        r.click("Save");
        assert!(r.app.editor.is_none());
        has(&r.app.find_event(&key).unwrap())
    };
    assert_eq!(change(&mut r, &[]), (true, vec![], false));
    assert_eq!(change(&mut r, &["When it ends"]), (true, vec![], true));
    assert_eq!(change(&mut r, &["When it starts"]), (false, popup(&[10, 0]), true));
    assert_eq!(change(&mut r, &["Add another"]), (false, popup(&[30, 10, 0]), true));
    // opened again it's all the way it was chosen, and nothing counts as changed
    let ev = r.app.find_event(&key).unwrap();
    r.app.open_edit(&ev);
    r.settle();
    let n = r.app.editor.as_ref().unwrap().notify.clone();
    assert!(n.default && n.start && n.end && n.more.len() == 1 && n.more[0].minutes == 30, "{n:?}");
    r.app.toast = None;
    r.key(Key::Escape); // leaves the title
    r.key(Key::Escape);
    assert!(r.app.editor.is_none() && r.app.toast.is_none());
    // a copy has the same ones
    r.app.open_duplicate(&ev);
    assert_eq!(r.app.editor.take().unwrap().notify, n);
    // closed without saving: Undo brings the change back
    r.app.open_edit(&ev);
    r.settle();
    r.click("When it ends");
    r.key(Key::Escape);
    assert!(r.app.find_event(&key).unwrap().notify_end && r.has("Changes not saved"));
    r.click("Undo");
    assert!(!r.app.editor.as_ref().unwrap().notify.end);
    r.click("Save");
    assert_eq!(has(&r.app.find_event(&key).unwrap()), (false, popup(&[30, 10, 0]), false));
    // none of it
    assert_eq!(change(&mut r, &["Calendar default: 10 minutes before", "When it starts", crate::theme::icon::CLOSE]), (false, vec![], false));
    // all-day events have no start or end to notify about
    assert_eq!(change(&mut r, &["When it starts", "When it ends"]), (false, popup(&[0]), true));
    let ev = r.app.find_event(&key).unwrap();
    r.app.open_edit(&ev);
    r.settle();
    r.click("All day");
    assert!(!r.has("When it starts") && !r.has("When it ends"));
    // they have the calendar's instead, or their own: at a time of the day, not "15 hours before"
    let n = |r: &Rig| r.app.editor.as_ref().unwrap().notify.clone();
    assert!(n(&r).default);
    r.click("Add another");
    assert!(!n(&r).default, "it's either those or its own");
    assert!(r.has("before at") && r.has("09:00") && n(&r).more[0].minutes == 900);
    // with a time again it's the way it was
    r.click("All day");
    assert!(n(&r).start && n(&r).end && n(&r).more.is_empty());
    r.click("All day");
    assert_eq!(n(&r).more[0].minutes, 900);
    r.key(Key::Escape);
    assert_eq!(change(&mut r, &["All day"]), (true, vec![], false));
    // the popup says when
    assert_eq!(change(&mut r, &["Add another"]), (false, popup(&[900]), false));
    r.app.popup = Some(crate::app::Popup { key: key.clone(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0 });
    r.settle();
    assert!(r.has("Notification 1 day before at 09:00"));
}

/// An event that's dragged from the hours to the whole day (or back) has the calendar's default
/// notifications then: "10 minutes before" means something else there.
#[test]
fn notifications_of_a_dragged_event() {
    use crate::model::{Reminder, local_midnight};
    let mut r = Rig::new(1250.0, 820.0, true);
    let mut ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    (ev.use_default_reminders, ev.reminders) = (false, vec![Reminder { method: "popup".into(), minutes: 10 }]);
    r.app.insert_local(ev.clone());
    let day = ev.start_date();
    let at = |r: &mut Rig, all_day: bool| {
        let now = r.app.find_event(&ev.key()).unwrap();
        let (s, e) = if all_day { (local_midnight(day), local_midnight(day + chrono::Duration::days(1))) } else { (ev.start, ev.end) };
        r.app.request_reschedule(ev.key(), s, e, all_day);
        let new = r.app.find_event(&ev.key()).unwrap();
        (now.reminders.len(), new.all_day, new.use_default_reminders, new.reminders.len())
    };
    assert_eq!(at(&mut r, false), (1, false, false, 1), "nothing changed");
    assert_eq!(at(&mut r, true), (1, true, true, 0));
    r.app.undo_last();
    assert_eq!(r.app.find_event(&ev.key()).unwrap().reminders.len(), 1);
}

/// Google takes five; the one at the end isn't among them.
#[test]
fn five_notifications_at_most() {
    let mut r = Rig::new(1250.0, 820.0, true);
    let ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    r.app.open_edit(&ev);
    r.settle();
    for n in 1..=4 {
        r.click("Add another");
        assert_eq!(r.app.editor.as_ref().unwrap().notify.more.len(), n);
    }
    assert!(!r.has("Add another"));
    let n = |r: &Rig| r.app.editor.as_ref().unwrap().notify.clone();
    r.click("When it starts");
    assert!(!n(&r).start, "that would be six");
    r.click("When it ends");
    assert!(n(&r).end);
    r.click("Calendar default: 10 minutes before");
    r.click("When it starts");
    assert!(!n(&r).default && n(&r).start);
}

/// Settings: the same for every event.
#[test]
fn every_event_notifies() {
    let mut r = Rig::new(1250.0, 820.0, true);
    r.app.toast = None;
    let ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
    r.key(Key::S);
    r.click("Notifications");
    r.click("Notify me when it starts");
    r.click("Notify me when it ends");
    r.key(Key::Escape);
    let s = crate::config::Settings::load();
    assert!(s.notify_every_start && s.notify_every_end, "the helper reads them from there");
    // the editor says so
    r.app.open_edit(&ev);
    r.settle();
    assert!(r.has("Settings: every event also notifies when it starts and when it ends."));
    // without desktop notifications there's nobody to notify at the end
    r.app.settings.notifications = false;
    r.frames(2);
    assert!(!r.has("Settings: every event"));
    r.click("When it ends");
    assert!(r.has("Desktop notifications are off in Settings"));
}

/// Pictures of everything about notifications.
#[test]
#[ignore]
fn notify_looks() {
    for dark in [true, false] {
        let mut r = Rig::new(1250.0, 820.0, dark);
        let name = |s: &str| format!("notify-{s}-{}", if dark { "dark" } else { "light" });
        r.app.toast = None;
        let ev = r.app.buckets.values().flatten().find(|e| e.title == "Gym").unwrap().clone();
        r.app.open_edit(&ev);
        r.settle();
        r.shot(&name("editor"));
        r.click("When it starts");
        r.click("When it ends");
        r.click("Add another");
        r.shot(&name("editor-mixed"));
        r.click("Save");
        r.app.toast = None;
        r.app.popup = Some(crate::app::Popup { key: ev.key(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0 });
        r.settle();
        r.shot(&name("popup"));
        r.app.popup = None;
        r.app.open_edit(&ev);
        r.settle();
        r.click("All day");
        r.shot(&name("editor-all-day"));
        r.key(Key::Escape);
        r.app.toast = None;
        r.key(Key::S);
        r.click("Notifications");
        r.shot(&name("settings"));
        r.click("Notify me when it ends");
        r.key(Key::Escape);
        r.app.open_edit(&ev);
        r.settle();
        r.shot(&name("editor-every"));
        r.key(Key::Escape);
        r.app.toast = None;
        r.app.open_planner();
        r.settle();
        r.move_to(pos2(200.0, 500.0));
        r.wheel(-800.0);
        r.click("More settings");
        r.move_to(pos2(200.0, 500.0));
        r.wheel(-1200.0);
        r.shot(&name("planner"));
        r.click("When each ends");
        r.click("Add another");
        r.move_to(pos2(200.0, 500.0));
        r.wheel(-1200.0);
        r.shot(&name("planner-mixed"));
        let p = r.find("When each ends").center();
        r.move_to(p);
        r.frames(60);
        r.shot(&name("planner-tip"));
        r.app.settings.notifications = false;
        r.move_to(pos2(200.0, 500.0));
        r.wheel(-1200.0);
        r.shot(&name("planner-off"));
        r.app.planner = None;
        r.app.open_edit(&ev);
        r.settle();
        r.click("When it ends");
        r.shot(&name("editor-off"));
        let p = r.find("When it ends").center();
        r.move_to(p);
        r.frames(60);
        r.shot(&name("editor-tip"));
        r.app.settings = Default::default();
    }
}
