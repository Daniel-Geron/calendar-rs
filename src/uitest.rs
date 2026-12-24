//! Runs the whole app with its demo data but without a window, for tests: feeds it clicks and
//! typing, finds things by the text on screen, times frames and can save pictures.
//!
//! `GCAL_UI_SHOTS=<folder>` makes `Rig::shot` write PNGs there. Nothing touches the real settings
//! or a Google account (see `config::data_dir` and `config::demo`).

use crate::app::App;
use crate::backend::App as _;
use crate::raster::{self, Canvas, Target, Textures};
use egui::epaint::{ClippedShape, Shape};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2, pos2, vec2};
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
}

impl Rig {
    pub fn new(w: f32, h: f32, dark: bool) -> Rig {
        Rig::scaled(w, h, dark, 1.0)
    }

    /// `w` and `h` in points, on a screen with this scaling.
    pub fn scaled(w: f32, h: f32, dark: bool, scale: f32) -> Rig {
        crate::planui::NOW.set(None);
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
        };
        r.settle();
        r
    }

    /// One frame (1/60 s later). `paint`: also draw it, as the real window would.
    pub fn frame(&mut self, paint: bool) -> Times {
        self.time += 1.0 / 60.0;
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            focused: true,
            max_texture_side: Some(8192),
            events: std::mem::take(&mut self.events),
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
        self.frames(16);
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

    pub fn ctrl(&mut self, key: Key) {
        self.mods = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        self.key(key);
        self.mods = Modifiers::NONE;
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
    pub fn push_wheel(&mut self, dy: f32) {
        self.events.push(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, dy),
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
                        out.push((t.galley.job.text.clone(), r));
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
fn png(px: &[u32], w: usize, h: usize) -> Vec<u8> {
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
    r.app.popup = Some(crate::app::Popup { key: ev.key(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0, confirm_delete: false });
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
    r.app.popup = Some(crate::app::Popup { key: alone.key(), anchor: Rect::from_min_size(pos2(500.0, 300.0), vec2(80.0, 20.0)), opened: 0, confirm_delete: false });
    r.settle();
    assert!(r.has("Gym") && !r.has("Email guests"));
}
