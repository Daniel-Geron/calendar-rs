//! Quick create: clicking or dragging on empty space puts a draft block on the calendar with a
//! small card next to it (title, when, calendar), instead of opening the full editor. The draft
//! can be moved and stretched on the grid while the card is open.

use crate::app::App;
use crate::bidi;
use crate::editor::Editor;
use crate::inputs::time_box;
use crate::model::*;
use crate::planui::menu_row;
use crate::theme::{font, icon};
use crate::views;
use chrono::{DateTime, Duration, Local};
use egui::{self, Align, Button, Color32, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, Rect, RichText, Sense, Stroke, pos2, vec2};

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
        let mut e = Event {
            id: DRAFT_ID.into(),
            cal_id: ed.cal_id.clone(),
            title: ed.title.trim().to_string(),
            all_day: ed.all_day,
            start,
            end,
            ..Default::default()
        };
        if ed.task {
            // (the way tasks are drawn: they take no time)
            e.cal_id = crate::tasks::TASKS_CAL.into();
            e.end = if ed.all_day { days_later(&start, 1) } else { start + Duration::minutes(30) };
        }
        Some(e)
    }

    pub fn set_draft_anchor(&mut self, r: Rect) {
        if let Some(q) = &mut self.quick {
            q.anchor = r;
        }
    }

    /// The draft was moved or stretched.
    pub fn set_draft_times(&mut self, start: DateTime<Local>, end: DateTime<Local>, all_day: bool) {
        let Some(q) = &mut self.quick else { return };
        let ed = &mut q.ed;
        if ed.all_day != all_day {
            (ed.all_day, ed.transparent) = (all_day, all_day);
        }
        ed.sd = start.date_naive();
        ed.sm = minute_of_day(&start);
        ed.ed = if all_day { (end - Duration::days(1)).date_naive().max(ed.sd) } else { end.date_naive() };
        ed.em = minute_of_day(&end);
        ed.picker_month = month_start(ym_of(ed.sd));
        ed.first_frame = true; // back to typing the title
    }

    pub fn quick_ui(&mut self, ctx: &egui::Context) {
        let dragging = self.drag.as_ref().is_some_and(|d| d.key.1 == DRAFT_ID) || self.day_drag.as_ref().is_some_and(|d| d.key.1 == DRAFT_ID);
        if dragging {
            return; // the card comes back where the draft is dropped
        }
        let Some(mut q) = self.quick.take() else { return };
        let pal = self.pal;
        // (Enter, Esc and clicks are for an open list first)
        let list_open = egui::Popup::is_any_open(ctx);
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
        let id = Id::unique("quick_create");
        let h = ctx.memory(|m| m.area_rect(id)).map_or(230.0, |r| r.height());
        let y = a.top().clamp(10.0, (screen.bottom() - h - 10.0).max(10.0));

        let shown = egui::Window::new("quick")
            .id(id)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos2(x, y))
            .constrain(true)
            .frame(Frame::popup(&ctx.global_style()).fill(pal.bg).corner_radius(CornerRadius::same(16)).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                ui.set_width(w);
                let title = bidi::text_edit(ui, &mut q.ed.title, font(18.0), false, "quick_title", |t| {
                    t.hint_text(RichText::new("Add title").size(18.0)).desired_width(f32::INFINITY).margin(Margin::symmetric(8, 6))
                });
                if q.ed.first_frame {
                    title.request_focus();
                    q.ed.first_frame = false;
                }
                ui.add_space(6.0);
                self.quick_when(ui, &mut q.ed);
                self.quick_where(ui, &mut q.ed);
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
        let top = self.editor.is_none() && self.modal.is_none() && self.scope.is_none() && !list_open;
        if let Some(r) = &shown {
            crate::anim::pop(ctx, "quick_create", r.response.layer_id, r.response.rect, 6.0);
            if top && q.opened != self.frame_nr && r.response.clicked_elsewhere() {
                let on_draft = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| q.anchor.contains(p));
                keep = on_draft;
            }
        }
        if top && ctx.input(|i| i.key_pressed(Key::Escape)) {
            keep = q.ed.picker != 0;
            q.ed.picker = 0;
        }
        if top && ctx.input(|i| i.key_pressed(Key::Enter)) {
            save = true;
        }
        if more {
            q.ed.first_frame = true;
            q.ed.error = None;
            q.ed.picker = 0;
            self.editor = Some(q.ed);
            return;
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

    /// The day and the time, which can be changed right there.
    fn quick_when(&mut self, ui: &mut egui::Ui, ed: &mut Editor) {
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        let days = ed.all_day && !ed.task && ed.ed > ed.sd;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_sized([18.0, 30.0], egui::Label::new(RichText::new(icon::CLOCK).size(14.0).color(pal.dim)));
            let name = if days { format!("{} – {}", day_label(ed.sd), day_label(ed.ed)) } else { day_label(ed.sd) };
            if ui.add(Button::selectable(ed.picker == 1, name)).on_hover_text("Another day").clicked() {
                ed.picker = if ed.picker == 1 { 0 } else { 1 };
                ed.picker_month = month_start(ym_of(ed.sd));
            }
            if ed.all_day {
                if !days && ui.add(Button::new(RichText::new("Add time").color(pal.accent)).frame(false)).clicked() {
                    let usual = if ed.task { 30 } else { self.new_event_len() };
                    ed.set_all_day(false, usual, (ed.sd == self.today).then(|| minute_of_day(&right_now())));
                }
                return;
            }
            let mut m = ed.sm;
            if time_box(ui, "quick_start", &mut m, None, h24) {
                ed.set_start(m);
            }
            if ed.task {
                return;
            }
            ui.label("–");
            let mut m = ed.em;
            if time_box(ui, "quick_end", &mut m, Some(ed.sm), h24) {
                ed.set_end(m);
            }
            if ed.ed > ed.sd {
                ui.label(RichText::new("+1").size(11.0).color(pal.dim)).on_hover_text(format!("It ends on {}", day_label(ed.ed)));
            }
        });
        if ed.picker == 1 {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    if let Some(d) = views::mini_month(ui, "quick", &mut ed.picker_month, ed.sd, self.today, self.settings.week_starts_monday, pal, None, true, None) {
                        ed.set_day(d);
                        ed.picker = 0;
                        let (a, b) = self.visible_range();
                        if d < a || d > b {
                            self.go_to(d);
                        }
                    }
                });
            });
        }
    }

    /// The calendar it goes to (or the list, for a task), if there's more than one.
    fn quick_where(&mut self, ui: &mut egui::Ui, ed: &mut Editor) {
        let pal = self.pal;
        let list: Vec<(String, String, Color32)> = if ed.task {
            let color = self.cal(crate::tasks::TASKS_CAL).map_or(pal.accent, |c| rgb(c.color));
            self.task_lists.iter().map(|l| (l.id.clone(), l.title.clone(), color)).collect()
        } else {
            self.calendars.iter().filter(|c| c.writable).map(|c| (c.id.clone(), c.name.clone(), rgb(c.color))).collect()
        };
        if list.len() < 2 {
            return;
        }
        let cur = if ed.task { &mut ed.task_list } else { &mut ed.cal_id };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let chosen = list.iter().find(|c| c.0 == *cur);
            let (r, _) = ui.allocate_exact_size(vec2(18.0, 30.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.5, chosen.map_or(pal.accent, |c| c.2));
            let name = bidi::one_line(ui, chosen.map_or("", |c| c.1.as_str()), 190.0);
            ComboBox::from_id_salt("quick_cal").selected_text(name).width(215.0).show_ui(ui, |ui| {
                for (id, name, color) in &list {
                    if menu_row(ui, pal, *color, name, id == cur).clicked() {
                        *cur = id.clone();
                        ui.close();
                    }
                }
            });
        });
    }
}
