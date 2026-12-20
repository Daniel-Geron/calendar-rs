//! Quick create: clicking or dragging on empty space puts a draft block on the calendar with a
//! small card next to it (title, Save, More options), instead of opening the full editor. The
//! draft can be moved and stretched on the grid while the card is open.

use crate::app::{App, describe_when};
use crate::editor::Editor;
use crate::model::*;
use crate::theme::{font, icon};
use chrono::{DateTime, Duration, Local};
use egui::{self, Align, Button, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Rect, RichText, Stroke, pos2, vec2};

/// Event id of the draft block shown in the views.
pub const DRAFT_ID: &str = "__draft";

pub struct Quick {
    pub ed: Editor,
    /// Where the draft is on screen (updated by the view that draws it).
    pub anchor: Rect,
    pub opened: u64,
    /// Scroll the draft into view (it was made with Create, not by clicking the grid).
    pub reveal: bool,
}

impl App {
    pub fn open_quick(&mut self, start: DateTime<Local>, end: DateTime<Local>, all_day: bool, anchor: Rect) {
        let Some(cal) = self.default_cal() else {
            self.notify("You don't have a calendar you can add events to.".into());
            return;
        };
        self.popup = None;
        self.close_quick();
        self.quick = Some(Quick { ed: self.blank_editor(cal, start, end, all_day), anchor, opened: self.frame_nr, reveal: false });
    }

    /// Closes the card; what was typed in it can be brought back with Undo.
    pub fn close_quick(&mut self) {
        if let Some(q) = self.quick.take() {
            self.discard_editor(q.ed, Some(q.anchor));
        }
    }

    /// Something was typed in the card.
    pub fn quick_typed(&self) -> bool {
        self.quick.as_ref().is_some_and(|q| !q.ed.is_blank())
    }

    /// The draft as an event, for the views to draw.
    pub fn draft_event(&self) -> Option<Event> {
        let ed = &self.quick.as_ref()?.ed;
        let (start, end) = Self::editor_times(ed);
        Some(Event {
            id: DRAFT_ID.into(),
            cal_id: if ed.task { crate::tasks::TASKS_CAL.into() } else { ed.cal_id.clone() },
            title: ed.title.trim().to_string(),
            all_day: ed.all_day,
            start,
            end,
            ..Default::default()
        })
    }

    pub fn set_draft_anchor(&mut self, r: Rect) {
        if let Some(q) = &mut self.quick {
            q.anchor = r;
        }
    }

    /// The draft was moved or stretched.
    pub fn set_draft_times(&mut self, start: DateTime<Local>, end: DateTime<Local>) {
        let Some(q) = &mut self.quick else { return };
        let ed = &mut q.ed;
        ed.sd = start.date_naive();
        ed.sm = minute_of_day(&start);
        ed.ed = if ed.all_day { (end - Duration::days(1)).date_naive().max(ed.sd) } else { end.date_naive() };
        ed.em = minute_of_day(&end);
        ed.picker_month = month_start(ym_of(ed.sd));
        ed.first_frame = true; // back to typing the title
    }

    pub fn quick_ui(&mut self, ctx: &egui::Context) {
        let dragging = self.drag.as_ref().is_some_and(|d| d.key.1 == DRAFT_ID) || self.day_drag.as_ref().is_some_and(|d| d.key.1 == DRAFT_ID);
        if dragging {
            return; // the card comes back where the draft is dropped
        }
        let Some(when) = self.draft_event().map(|e| describe_when(&e, self.settings.use_24h)) else { return };
        let Some(mut q) = self.quick.take() else { return };
        let pal = self.pal;
        let (mut keep, mut save, mut more) = (true, false, false);

        let w = 330.0;
        let outer = w + 32.0;
        let screen = ctx.content_rect();
        let a = q.anchor;
        let x = if a.right() + 10.0 + outer <= screen.right() - 10.0 {
            a.right() + 10.0
        } else if a.left() - 10.0 - outer >= 10.0 {
            a.left() - 10.0 - outer
        } else {
            screen.right() - outer - 24.0 // the block fills the width (day view): cover its empty end
        };
        let y = a.top().clamp(10.0, (screen.bottom() - 210.0).max(10.0));

        let shown = egui::Window::new("quick")
            .id(Id::unique("quick_create"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos2(x, y))
            .constrain(true)
            .frame(Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(16)).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                ui.set_width(w);
                let title = crate::bidi::text_edit(ui, &mut q.ed.title, font(18.0), false, "quick_title", |t| {
                    t.hint_text("Add title").desired_width(f32::INFINITY).margin(Margin::symmetric(8, 6))
                });
                if q.ed.first_frame {
                    title.request_focus();
                    q.ed.first_frame = false;
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::CLOCK).size(14.0).color(pal.dim));
                    ui.label(RichText::new(when).color(pal.text));
                });
                if let Some(e) = &q.ed.error {
                    ui.label(RichText::new(e).color(pal.danger));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    for (task, label) in [(false, "Event"), (true, "Task")] {
                        let sel = q.ed.task == task;
                        let b = Button::new(RichText::new(label).size(12.5).color(if sel { pal.on_accent } else { pal.text }))
                            .fill(if sel { pal.accent } else { Color32::TRANSPARENT })
                            .stroke(Stroke::new(1.0, pal.line))
                            .corner_radius(CornerRadius::same(13))
                            .min_size(vec2(52.0, 26.0));
                        if ui.add(b).clicked() && !sel {
                            q.ed.task = task;
                            q.ed.error = None;
                            q.ed.first_frame = true;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let b = Button::new(RichText::new("Save").color(pal.on_accent)).fill(pal.accent).corner_radius(CornerRadius::same(16)).min_size(vec2(64.0, 32.0));
                        save |= ui.add(b).on_hover_text("Enter").clicked();
                        more |= ui.add(Button::new(RichText::new("More options").color(pal.accent)).frame(false).min_size(vec2(90.0, 32.0))).clicked();
                    });
                });
            });

        // dialogs on top get the keys and clicks
        let top = self.editor.is_none() && self.modal.is_none() && self.scope.is_none();
        if let Some(r) = &shown {
            crate::anim::pop(ctx, "quick_create", r.response.layer_id, r.response.rect, 6.0);
            if top && q.opened != self.frame_nr && r.response.clicked_elsewhere() {
                let on_draft = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| q.anchor.contains(p));
                keep = on_draft;
            }
        }
        if top && ctx.input(|i| i.key_pressed(Key::Escape)) {
            keep = false;
        }
        if top && ctx.input(|i| i.key_pressed(Key::Enter)) {
            save = true;
        }
        if more {
            q.ed.first_frame = true;
            q.ed.error = None;
            if q.ed.task {
                q.ed.ed = q.ed.sd;
            }
            self.editor = Some(q.ed);
            return;
        }
        if save {
            self.forget_undo(); // saving may offer its own
        }
        if save && self.save_editor(&mut q.ed) {
            return;
        }
        if save {
            q.ed.first_frame = true;
        }
        if keep {
            self.quick = Some(q);
        } else {
            self.discard_editor(q.ed, Some(q.anchor));
            // or the next shortcut key would still count as typing
            ctx.memory_mut(|m| m.stop_text_input());
            ctx.request_repaint();
        }
    }
}
