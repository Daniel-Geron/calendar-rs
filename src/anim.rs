//! Short UI transitions: dialogs and popups grow in from slightly smaller, the calendar slides
//! when you go to the next or previous week (or month…), and fades when you switch views.
//!
//! The app repaints only when something changes, so each transition asks for frames only
//! while it runs (about a sixth of a second).

use egui::emath::{TSTransform, easing};
use egui::layers::ShapeIdx;
use egui::{Context, Id, LayerId, Rect, Ui, vec2};

/// Length of a transition, in seconds. Also used as egui's `animation_time`, which fades
/// in every popup, menu, dropdown, tooltip and dialog.
pub const DUR: f32 = 0.16;

/// Eased 0→1 progress of an "appear" animation for something drawn under `id` this frame.
/// It starts over whenever the thing wasn't drawn on the previous frame.
pub fn appear(ctx: &Context, id: Id) -> f32 {
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let key = id.with("appear");
    let (start, _) = ctx
        .data(|d| d.get_temp::<(f64, u64)>(key))
        .filter(|(_, last)| frame <= last + 1)
        .unwrap_or((now, frame));
    ctx.data_mut(|d| d.insert_temp(key, (start, frame)));
    progress(ctx, start)
}

fn progress(ctx: &Context, start: f64) -> f32 {
    let now = ctx.input(|i| i.time);
    let t = ((now - start) as f32 / DUR).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    easing::cubic_out(t)
}

/// Grows a layer (a dialog or popup) from 96% around its center and slides it `dy` points
/// into place. Input follows the transform, so clicks land where things are drawn.
pub fn pop_in(ctx: &Context, layer: LayerId, rect: Rect, t: f32, dy: f32) {
    let s = 0.96 + 0.04 * t;
    let c = rect.center().to_vec2();
    ctx.set_transform_layer(layer, TSTransform::new(c * (1.0 - s) + vec2(0.0, dy * (1.0 - t)), s));
}

/// One call for a dialog or popup shown this frame: `key` names it, `dy` is how far it slides.
pub fn pop(ctx: &Context, key: &str, layer: LayerId, rect: Rect, dy: f32) {
    let id = Id::unique(key);
    let t = appear(ctx, id);
    pop_in(ctx, layer, rect, t, dy);
    // (when something unfolds in it, it takes a few frames to grow and find its place)
    let place = id.with("place");
    if ctx.data(|d| d.get_temp(place)) != Some(rect) {
        ctx.data_mut(|d| d.insert_temp(place, rect));
        ctx.request_repaint();
    }
}

/// Eased 0→1 progress since `value` (of the thing called `id`) last changed. 1 at first.
pub fn since_change(ctx: &Context, id: Id, value: u32) -> f32 {
    let now = ctx.input(|i| i.time);
    let start = match ctx.data(|d| d.get_temp::<(u32, f64)>(id)) {
        Some((v, start)) if v == value => start,
        Some(_) => now,
        None => now - 1.0,
    };
    ctx.data_mut(|d| d.insert_temp(id, (value, start)));
    progress(ctx, start)
}

/// Draws pages of something, sliding them sideways when the shown period moves (`period`: a
/// day number for its first day) and fading them when the view changes (`view`). `key` names
/// what it is.
pub fn page<R>(ui: &mut Ui, key: &str, view: u32, period: i64, add: impl FnOnce(&mut Ui) -> R) -> R {
    let ctx = ui.ctx().clone();
    let key = Id::unique(("page_transition", key));
    // (view, period, start time, direction)
    let prev = ctx.data(|d| d.get_temp::<(u32, i64, f64, f32)>(key));
    let now = ctx.input(|i| i.time);
    let state = match prev {
        None => (view, period, now - 1.0, 0.0),
        Some((v, p, start, dir)) if v == view && p == period => (v, p, start, dir),
        Some((v, p, _, _)) => {
            let dir = if v != view { 0.0 } else { (period - p).signum() as f32 };
            (view, period, now, dir)
        }
    };
    ctx.data_mut(|d| d.insert_temp(key, state));
    let t = progress(&ctx, state.2);
    if t >= 1.0 {
        // in a scope here too: scroll areas are remembered by the ui they are in, so without
        // it the scroll position set during the transition would be lost at its end
        return ui.scope(add).inner;
    }
    let layer = ui.layer_id();
    let first = ctx.graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
    let r = ui
        .scope(|ui| {
            ui.multiply_opacity(0.2 + 0.8 * t);
            add(ui)
        })
        .inner;
    let (dir, inv) = (state.3, 1.0 - t);
    let delta = if dir == 0.0 { vec2(0.0, 10.0 * inv) } else { vec2(48.0 * dir * inv, 0.0) };
    // move what was just drawn but keep its clipping, so it slides under the panel's edge
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for i in first..list.next_idx().0 {
            list.mutate_shape(ShapeIdx(i), |s| s.shape.translate(delta));
        }
    });
    r
}
