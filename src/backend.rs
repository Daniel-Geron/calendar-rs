//! Minimal native runner: winit window + egui-winit input + CPU rendering via softbuffer (GDI).
//! Replaces eframe so that no OpenGL/Direct3D driver gets loaded into the process.

use crate::config::WindowPlace;
use crate::raster::{self, Canvas, Target, Textures};
use egui::{ViewportBuilder, ViewportId};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

pub trait App {
    /// Non-UI work (draining channels, timers). Called before every `ui`.
    fn logic(&mut self, ctx: &egui::Context);
    fn ui(&mut self, ui: &mut egui::Ui);
    /// The user wants to close the window. `false`: it stays, they have to know something first.
    fn may_close(&mut self) -> bool {
        true
    }
    /// The user closed the window.
    fn on_close(&mut self, _window: Option<WindowPlace>) {}
    /// It was closed `_waited` ago, and is gone from the screen. What now?
    fn closed(&mut self, _waited: Duration) -> Closed {
        Closed::Exit
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Closed {
    Exit,
    /// Something is still on its way: ask again in a moment.
    Wait,
    /// Show the window again: the user has to know something.
    Show,
}

enum UserEvent {
    Repaint(Duration),
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    state: egui_winit::State,
    info: egui::ViewportInfo,
    /// How many frames a second the screen it's on shows.
    hz: f32,
}

struct Runner<A: App, F: FnOnce(&egui::Context) -> A> {
    ctx: egui::Context,
    builder: ViewportBuilder,
    /// Where to put the window (where it was last time).
    place: Option<WindowPlace>,
    make: Option<F>,
    app: Option<A>,
    gfx: Option<Gfx>,
    textures: Textures,
    canvas: Canvas,
    next_repaint: Option<Instant>,
    last_paint: Instant,
    /// Draw the whole picture next time: a texture was replaced, which can change how anything
    /// looks.
    draw_all: bool,
    /// Copy the whole picture to the window next time, not just what changed in it.
    show_all: bool,
    clear_color: u32,
    /// Since when the window is closed.
    closed: Option<Instant>,
}

pub fn run<A: App, F: FnOnce(&egui::Context) -> A>(builder: ViewportBuilder, place: Option<WindowPlace>, make: F) -> Result<(), String> {
    let place = place.filter(|_| std::env::var_os("UI_TEST_POS").is_none());
    let mut builder = test_placement(builder);
    if place.is_some() {
        builder = builder.with_visible(false); // shown once it is in place
    }
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    let ctx = egui::Context::default();
    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();
    ctx.set_request_repaint_callback(move |info| {
        let _ = proxy.send_event(UserEvent::Repaint(info.delay));
    });
    // Short fades for popups, menus, dropdowns, dialogs and the sidebar (see anim.rs). Kept
    // brief so they never get in the way, and frames are only drawn while one runs.
    ctx.all_styles_mut(|s| s.animation_time = crate::anim::DUR);
    // Draw circles as real geometry instead of sampling pre-rasterized discs from the atlas.
    ctx.tessellation_options_mut(|o| o.prerasterized_discs = false);
    let mut runner = Runner {
        ctx,
        builder,
        place,
        make: Some(make),
        app: None,
        gfx: None,
        textures: Textures::default(),
        canvas: Canvas::default(),
        next_repaint: None,
        last_paint: Instant::now(),
        draw_all: true,
        show_all: true,
        clear_color: 0,
        closed: None,
    };
    event_loop.run_app(&mut runner).map_err(|e| e.to_string())
}

impl<A: App, F: FnOnce(&egui::Context) -> A> Runner<A, F> {
    fn paint(&mut self) {
        let (Some(gfx), Some(app)) = (self.gfx.as_mut(), self.app.as_mut()) else { return };
        let window = gfx.window.clone();
        let began = Instant::now();
        self.last_paint = began;
        egui_winit::update_viewport_info(&mut gfx.info, &self.ctx, &window, false);
        let mut raw = gfx.state.take_egui_input(&window);
        raw.viewports.insert(ViewportId::ROOT, gfx.info.clone());

        let mut full = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx());
            app.ui(ui);
        });

        gfx.state.handle_platform_output(&window, full.platform_output);
        let mut repaint_delay = Duration::MAX;
        for (id, out) in full.viewport_output {
            if id != ViewportId::ROOT {
                continue;
            }
            let mut actions = vec![];
            egui_winit::process_viewport_commands(&self.ctx, &mut gfx.info, out.commands, &window, &mut actions);
            repaint_delay = out.repaint_delay;
        }

        for (id, deltas) in &full.textures_delta.set {
            for delta in deltas {
                self.draw_all |= delta.pos.is_none(); // (not when something is only added to it)
                self.textures.set(*id, delta);
            }
        }

        let t0 = Instant::now();
        let mut drawn = None;
        let size = window.inner_size();
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            let prims = self.ctx.tessellate(full.shapes, full.pixels_per_point);
            if gfx.surface.resize(w, h).is_ok() {
                if let Ok(mut buf) = gfx.surface.buffer_mut() {
                    let (w, h) = (size.width as usize, size.height as usize);
                    let whole = [0, 0, w, h];
                    let all = std::mem::take(&mut self.draw_all) || buf.age() != 1;
                    let changed = self.canvas.changed(&prims, full.pixels_per_point, w, h, all);
                    if let Some(area) = changed {
                        let mut target = Target { buf: &mut buf, w, h };
                        raster::paint(&mut target, &self.textures, &prims, full.pixels_per_point, self.clear_color, area);
                    }
                    let show = if std::mem::take(&mut self.show_all) || all || needs_whole_paint(&window) { Some(whole) } else { changed };
                    let show: Vec<_> = show.and_then(damage).into_iter().collect();
                    let _ = buf.present_with_damage(&show);
                    drawn = changed;
                }
            }
        }

        if std::env::var_os("GCAL_TRACE").is_some() {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::config::data_dir().join("trace.log")) {
                let _ = writeln!(f, "{}x{} ui {:?} draw {:?} {drawn:?}", size.width, size.height, t0 - began, t0.elapsed());
            }
        }
        for id in &full.textures_delta.free {
            self.textures.free(*id);
        }
        full.textures_delta.clear();
        self.repaint_in(repaint_delay);
    }

    /// Asks for a frame after `delay`. Never more often than the screen can show them: mice
    /// report up to a thousand moves a second.
    fn repaint_in(&mut self, delay: Duration) {
        let Some(gfx) = &self.gfx else { return };
        if delay >= Duration::from_secs(3600 * 24) {
            return;
        }
        let now = Instant::now();
        let t = (now + delay).max(self.last_paint + Duration::from_secs_f32(1.0 / gfx.hz));
        if t <= now {
            gfx.window.request_redraw();
        } else {
            self.next_repaint = Some(self.next_repaint.map_or(t, |n| n.min(t)));
        }
    }
}

fn refresh_rate(window: &Window) -> f32 {
    window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).map_or(60.0, |r| r as f32 / 1000.0).clamp(30.0, 500.0)
}

/// The changed part of the picture, as the window system wants it.
fn damage([l, t, r, b]: raster::Area) -> Option<softbuffer::Rect> {
    let n = |v: usize| NonZeroU32::new(v as u32);
    Some(softbuffer::Rect { x: l as u32, y: t as u32, width: n(r.checked_sub(l)?)?, height: n(b.checked_sub(t)?)? })
}

/// Windows lost (some of) what the window showed and wants it painted again.
fn needs_whole_paint(window: &Window) -> bool {
    use windows_sys::Win32::Graphics::Gdi::GetUpdateRect;
    hwnd(window).is_none_or(|h| unsafe { GetUpdateRect(h, std::ptr::null_mut(), 0) != 0 })
}

impl<A: App, F: FnOnce(&egui::Context) -> A> ApplicationHandler<UserEvent> for Runner<A, F> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let window = match egui_winit::create_window(&self.ctx, el, &self.builder) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("failed to create window: {e}");
                el.exit();
                return;
            }
        };
        if let Some(p) = self.place.take() {
            restore_place(&window, p);
        }
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface");
        let state = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            el,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(8192),
        );
        let mut info = egui::ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &self.ctx, &window, true);
        if let Some(make) = self.make.take() {
            self.app = Some(make(&self.ctx));
        }
        window.request_redraw();
        let hz = refresh_rate(&window);
        self.gfx = Some(Gfx { window, surface, state, info, hz });
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(gfx) = self.gfx.as_mut() else { return };
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Focused(true) | WindowEvent::ScaleFactorChanged { .. }) {
            gfx.hz = refresh_rate(&gfx.window); // it may be on another screen now
        }
        match &event {
            WindowEvent::RedrawRequested => {
                self.paint();
                return;
            }
            WindowEvent::CloseRequested => {
                if self.app.as_mut().is_some_and(|app| !app.may_close()) {
                    unminimize(&gfx.window);
                    gfx.window.focus_window();
                    gfx.window.request_redraw();
                    return;
                }
                let place = current_place(&gfx.window);
                gfx.window.set_visible(false);
                if let Some(app) = self.app.as_mut() {
                    app.on_close(place);
                }
                self.closed = Some(Instant::now()); // (see `about_to_wait`)
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.show_all = true;
                gfx.window.request_redraw();
            }
            WindowEvent::Focused(_) | WindowEvent::Occluded(_) | WindowEvent::Moved(_) => self.show_all = true,
            _ => {}
        }
        let resp = gfx.state.on_window_event(&gfx.window, &event);
        if resp.repaint {
            self.repaint_in(Duration::ZERO);
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, event: UserEvent) {
        let UserEvent::Repaint(delay) = event;
        self.repaint_in(delay);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let (Some(since), Some(gfx), Some(app)) = (self.closed, &self.gfx, &mut self.app) {
            // (starting the app again shows this window, see `notify::claim_main_instance`)
            let back = gfx.window.is_visible() == Some(true);
            match if back { Closed::Show } else { app.closed(since.elapsed()) } {
                Closed::Exit => return el.exit(),
                Closed::Wait => return el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(50))),
                Closed::Show => {
                    self.closed = None;
                    self.show_all = true;
                    gfx.window.set_visible(true);
                    unminimize(&gfx.window);
                    gfx.window.request_redraw();
                }
            }
        }
        match self.next_repaint {
            Some(t) if Instant::now() >= t => {
                self.next_repaint = None;
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
                el.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}

fn hwnd(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
        _ => None,
    }
}

fn unminimize(window: &Window) {
    if window.is_minimized() == Some(true) {
        window.set_minimized(false);
    }
}

/// The window's position and size (those it goes back to, when it is maximized or minimized).
fn current_place(window: &Window) -> Option<WindowPlace> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let h = hwnd(window)?;
    unsafe {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h, &mut wp) == 0 {
            return None;
        }
        let r = wp.rcNormalPosition;
        let minimized = wp.showCmd == SW_SHOWMINIMIZED as u32;
        let maximized = wp.showCmd == SW_SHOWMAXIMIZED as u32 || (minimized && wp.flags & WPF_RESTORETOMAXIMIZED != 0);
        Some(WindowPlace { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized })
    }
}

/// Puts a still-hidden window where it was and shows it. Windows moves it back on screen if
/// that monitor is gone.
fn restore_place(window: &Window, p: WindowPlace) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if let Some(h) = hwnd(window).filter(|_| p.right - p.left >= 200 && p.bottom - p.top >= 150) {
        unsafe {
            let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
            wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            wp.showCmd = SW_HIDE as u32;
            wp.rcNormalPosition = windows_sys::Win32::Foundation::RECT { left: p.left, top: p.top, right: p.right, bottom: p.bottom };
            // twice: moving to a monitor with another scale resizes the window the first time
            SetWindowPlacement(h, &wp);
            SetWindowPlacement(h, &wp);
        }
        if p.maximized {
            window.set_maximized(true);
        }
    }
    window.set_visible(true);
}

/// For automated testing only: `UI_TEST_POS=x,y` opens the window at that screen point
/// (e.g. on a second monitor) without taking focus, so tests don't get in the way.
fn test_placement(builder: ViewportBuilder) -> ViewportBuilder {
    let Ok(v) = std::env::var("UI_TEST_POS") else { return builder };
    let mut it = v.split(',').filter_map(|n| n.trim().parse::<f32>().ok());
    match (it.next(), it.next()) {
        (Some(x), Some(y)) => builder.with_position(egui::pos2(x, y)).with_active(false),
        _ => builder,
    }
}
