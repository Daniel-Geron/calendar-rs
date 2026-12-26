//! The calendars in the list on the left: showing and hiding them, their menu, and adding, renaming
//! and removing them.

use crate::api::{Api, status_of};
use crate::app::{App, Modal, Msg, Undo};
use crate::auth;
use crate::bidi;
use crate::birthdays::BIRTHDAYS_CAL;
use crate::changes::LIST;
use crate::editor::just_opened;
use crate::model::*;
use crate::remind;
use crate::tasks::TASKS_CAL;
use crate::theme::{self, bold, font, icon};
use crate::views;
use egui::{self, Align, Button, Color32, CornerRadius, Key, Layout, Margin, RichText, Sense, Stroke, vec2};
use std::sync::atomic::{AtomicBool, Ordering};

/// Calendar colors offered in the menu (Google's current palette).
pub const COLORS: [u32; 24] = [
    0xd50000, 0xe67c73, 0xf4511e, 0xf6bf26, 0x33b679, 0x0b8043, 0x039be5, 0x3f51b5,
    0x7986cb, 0x8e24aa, 0x616161, 0x795548, 0xad1457, 0xd81b60, 0xef6c00, 0xf09300,
    0xe4c441, 0x7cb342, 0xc0ca33, 0x009688, 0x4285f4, 0xb39ddb, 0x9e69af, 0xa79b8e,
];

/// Where Google adds a calendar by a link that isn't one of its own. (Other apps can't do that.)
const BY_LINK: &str = "https://calendar.google.com/calendar/u/0/r/settings/addbyurl";

/// A change to your list of calendars.
#[derive(Clone, Debug)]
pub enum CalChange {
    Color(String, [u8; 3]),
    /// (For everyone, if it's yours.)
    Name(String, String),
    /// The notifications its events have if they don't have their own.
    Reminders(String, Vec<Reminder>),
    /// Takes one off the list that isn't yours, or puts it (back) there.
    Remove(String),
    Add(Box<Calendar>),
}

/// The small dialogs about calendars.
pub enum CalAsk {
    New { name: String },
    Subscribe { id: String },
    Rename { id: String, name: String },
    Reminders { id: String, list: Vec<Reminder> },
    Delete { id: String },
}

impl App {
    /// Changes your list of calendars, here and at Google. It can be undone.
    pub fn change_calendar(&mut self, c: CalChange, said: &str) {
        if let Some(back) = self.do_calendar(c) {
            self.notify_undo(said, Undo::Calendar(back));
        }
    }

    pub fn undo_calendar(&mut self, back: CalChange) {
        if self.do_calendar(back).is_some() {
            self.notify("Change undone".into());
        }
    }

    /// Does that, and gives what takes it back.
    fn do_calendar(&mut self, c: CalChange) -> Option<CalChange> {
        let mut what = vec![LIST.to_string()];
        fn at<'a>(list: &'a mut [Calendar], id: &str) -> Option<&'a mut Calendar> {
            list.iter_mut().find(|c| c.id == id)
        }
        let list = &mut self.calendars;
        let (mut own, mut renamed) = (false, false);
        let back = match &c {
            CalChange::Color(id, x) => CalChange::Color(id.clone(), std::mem::replace(&mut at(list, id)?.color, *x)),
            CalChange::Name(id, x) => {
                let cal = at(list, id)?;
                (own, renamed) = (cal.owner, cal.renamed);
                cal.renamed |= !own;
                CalChange::Name(id.clone(), std::mem::replace(&mut cal.name, x.clone()))
            }
            CalChange::Reminders(id, x) => CalChange::Reminders(id.clone(), std::mem::replace(&mut at(list, id)?.default_reminders, x.clone())),
            CalChange::Remove(id) => {
                let i = list.iter().position(|c| c.id == *id)?;
                CalChange::Add(Box::new(list.remove(i)))
            }
            CalChange::Add(new) => {
                what.push(new.id.clone()); // (nothing is read from it until it's there)
                list.retain(|c| c.id != new.id);
                let mut here = (**new).clone();
                if here.color == [0; 3] {
                    here.color = [0x0b, 0x80, 0x43]; // (until Google says which one it got)
                }
                list.push(here);
                self.settings.cal_visible.insert(new.id.clone(), true);
                CalChange::Remove(new.id.clone())
            }
        };
        sort_calendars(&mut self.calendars);
        // (Google doesn't keep the color of those two for other apps)
        if let CalChange::Color(id, x) = &c
            && [TASKS_CAL, BIRTHDAYS_CAL].contains(&id.as_str())
        {
            *(if id == TASKS_CAL { &mut self.settings.tasks_color } else { &mut self.settings.birthdays_color }) = Some(*x);
            self.save_settings();
            return Some(back);
        }
        self.change(what, move |api: &Api| {
            let r = match &c {
                CalChange::Color(id, x) => api.set_calendar_color(id, *x),
                CalChange::Name(id, x) => api.rename_calendar(id, x, own, renamed),
                CalChange::Reminders(id, x) => api.set_default_reminders(id, x),
                CalChange::Remove(id) => api.unsubscribe(id),
                CalChange::Add(cal) => api.subscribe(cal),
            };
            Msg::CalendarsChanged(r.map(|_| String::new()))
        });
        Some(back)
    }

    // ------------------------------------------------------------------ the list

    pub fn calendar_list(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        if self.calendars.is_empty() {
            ui.label(RichText::new("Loading calendars…").color(pal.dim));
            return;
        }
        let (mine, other): (Vec<Calendar>, Vec<Calendar>) = self.calendars.iter().cloned().partition(|c| c.writable || [TASKS_CAL, BIRTHDAYS_CAL].contains(&c.id.as_str()));
        for (title, list) in [("My calendars", mine), ("Other calendars", other)] {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).font(bold(14.0)).color(pal.text));
                if title == "Other calendars" {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.menu_button(RichText::new(icon::ADD).size(12.0), |ui| self.add_calendar_menu(ui)).response.on_hover_text("Add other calendars");
                    });
                }
            });
            ui.add_space(2.0);
            for c in &list {
                let on = self.cal_visible(c);
                let (row, more) = views::calendar_row(ui, c, on, pal);
                if row.clicked() {
                    self.settings.cal_visible.insert(c.id.clone(), !on);
                    self.save_settings();
                }
                row.context_menu(|ui| self.calendar_menu(ui, c));
                egui::Popup::menu(&more).show(|ui| self.calendar_menu(ui, c));
            }
            ui.add_space(8.0);
        }
    }

    fn add_calendar_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(230.0);
        let mut ask = None;
        for (text, modal) in [
            ("Subscribe to a calendar…", Modal::Calendar(CalAsk::Subscribe { id: String::new() })),
            ("Holiday calendars…", Modal::Holidays),
            ("Create a new calendar…", Modal::Calendar(CalAsk::New { name: String::new() })),
        ] {
            if ui.button(text).clicked() {
                ask = Some(modal);
            }
        }
        if ask.is_some() {
            self.modal = ask;
            ui.close();
        }
        if ui.button("Import events from a file (.ics)…").clicked() {
            self.start_import();
            ui.close();
        }
    }

    /// The menu of a calendar: a right-click on it, or its ⋮.
    fn calendar_menu(&mut self, ui: &mut egui::Ui, c: &Calendar) {
        let pal = self.pal;
        ui.set_min_width(210.0);
        let mut show = None;
        if ui.button("Display this only").clicked() {
            show = Some(false);
        }
        if ui.button("Show all calendars").clicked() {
            show = Some(true);
        }
        if let Some(all) = show {
            for o in &self.calendars {
                self.settings.cal_visible.insert(o.id.clone(), all || o.id == c.id);
            }
            self.save_settings();
            ui.close();
        }
        ui.separator();
        ui.label(RichText::new("Color").size(12.0).color(pal.dim));
        let mut pick = None;
        egui::Grid::new(("calcol", &c.id)).spacing(vec2(4.0, 4.0)).show(ui, |ui| {
            for (k, hex) in COLORS.iter().enumerate() {
                let col = [(hex >> 16) as u8, (hex >> 8) as u8, *hex as u8];
                let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                ui.painter().circle_filled(r.center(), 9.0, rgb(col));
                if c.color == col {
                    theme::icon_in(ui.painter(), r.center(), icon::CHECK, 10.0, theme::on_color(rgb(col)));
                } else if resp.hovered() {
                    ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.5, pal.text));
                }
                if resp.clicked() {
                    pick = Some(col);
                }
                if k % 6 == 5 {
                    ui.end_row();
                }
            }
        });
        if let Some(col) = pick {
            if col != c.color {
                self.change_calendar(CalChange::Color(c.id.clone(), col), "Calendar color changed");
            }
            ui.close();
        }
        if c.id == TASKS_CAL {
            return;
        }
        ui.separator();
        if c.id == BIRTHDAYS_CAL {
            if ui.button("Add a birthday…").clicked() {
                self.new_birthday(self.today);
                ui.close();
            }
            return;
        }
        let id = c.id.clone();
        let mut ask = None;
        if ui.button("Rename…").clicked() {
            ask = Some(CalAsk::Rename { id: id.clone(), name: c.name.clone() });
        }
        if ui.button("Default notifications…").clicked() {
            ask = Some(CalAsk::Reminders { id: id.clone(), list: c.default_reminders.clone() });
        }
        if c.owner && !c.primary && ui.button("Delete…").clicked() {
            ask = Some(CalAsk::Delete { id: id.clone() });
        }
        if ask.is_some() {
            self.modal = ask.map(Modal::Calendar);
            ui.close();
        }
        if !c.owner && ui.button("Remove from the list").clicked() {
            self.change_calendar(CalChange::Remove(id), "Calendar removed");
            ui.close();
        }
        ui.separator();
        ui.set_max_width(210.0);
        ui.add(egui::Label::new(RichText::new(&c.id).size(11.0).color(pal.dim)).truncate()).on_hover_text(&c.id);
    }

    // ------------------------------------------------------------------ the dialogs

    pub fn calendar_dialog(&mut self, ui: &mut egui::Ui, ask: &mut CalAsk, keep: &mut bool) {
        let pal = self.pal;
        let (first, list_open) = (just_opened(ui), egui::Popup::is_any_open(ui.ctx()));
        ui.set_width(360.0);
        let (title, button) = match ask {
            CalAsk::New { .. } => ("New calendar", "Create"),
            CalAsk::Subscribe { .. } => ("Subscribe to a calendar", "Add"),
            CalAsk::Rename { .. } => ("Rename calendar", "Save"),
            CalAsk::Reminders { .. } => ("Default notifications", "Save"),
            CalAsk::Delete { .. } => ("Delete this calendar?", "Delete"),
        };
        ui.label(RichText::new(title).size(20.0));
        let small = |ui: &mut egui::Ui, text: &str| ui.label(RichText::new(text).size(12.5).color(pal.dim));
        let name_of = |app: &App, id: &str| app.cal(id).map(|c| c.name.clone()).unwrap_or_default();
        if let CalAsk::Reminders { id, .. } | CalAsk::Delete { id } = &*ask {
            crate::app::bidi_text(ui, &name_of(self, id), font(14.0), pal.text, 1);
        }
        ui.add_space(6.0);
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
            let r = bidi::text_edit(ui, text, font(15.0), false, "calendar", |t| t.hint_text(hint).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 7)));
            // (Enter leaves the box: when it's not the answer yet, typing goes on)
            if first || (enter && r.lost_focus()) {
                r.request_focus();
            }
        };
        let ready = match ask {
            CalAsk::New { name } | CalAsk::Rename { name, .. } => {
                field(ui, name, "Name");
                !name.trim().is_empty()
            }
            CalAsk::Subscribe { id } => {
                small(ui, "The email address of someone who shares their calendar with you, a calendar's ID, or a link to one in Google Calendar.");
                ui.add_space(4.0);
                field(ui, id, "Email address, ID or link");
                let ok = calendar_id(id).is_some();
                if !ok && id.contains("://") {
                    ui.add_space(4.0);
                    small(ui, "Google only adds links from elsewhere on its own website. The calendar shows here after that.");
                    if ui.link("Open that page").clicked() {
                        open_web(BY_LINK);
                    }
                }
                ok
            }
            CalAsk::Reminders { list, .. } => {
                small(ui, "Events with a time have these if they don't have notifications of their own, on your phone too.");
                ui.add_space(4.0);
                remind::reminder_rows(ui, list, true, false, self.settings.use_24h);
                if list.len() < remind::MOST && ui.button("Add notification").clicked() {
                    let new = [10, 30, 60, 5, 1440].into_iter().find(|m| list.iter().all(|r| r.minutes != *m)).unwrap_or(15);
                    list.push(Reminder { method: "popup".into(), minutes: new });
                }
                true
            }
            CalAsk::Delete { .. } => {
                small(ui, "All of its events are deleted too, for everyone it's shared with. This can't be undone.");
                true
            }
        };
        ui.add_space(14.0);
        let deletes = matches!(ask, CalAsk::Delete { .. });
        let mut go = ready && !deletes && !list_open && enter;
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), |ui| {
            let b = Button::new(RichText::new(button).color(if deletes { Color32::WHITE } else { pal.on_accent })).fill(if deletes { pal.danger } else { pal.accent }).corner_radius(CornerRadius::same(18)).min_size(vec2(72.0, 34.0));
            go |= ui.add_enabled(ready, b).clicked();
            if ui.add(Button::new("Cancel").frame(false).min_size(vec2(72.0, 34.0))).clicked() {
                *keep = false;
            }
        });
        if go {
            *keep = false;
            self.answer_calendar(ask);
        }
    }

    fn answer_calendar(&mut self, ask: &CalAsk) {
        match ask {
            CalAsk::New { name } => {
                let (name, tz) = (name.trim().to_string(), self.calendars.iter().find(|c| c.primary).and_then(|c| c.time_zone.clone()));
                if self.demo {
                    let new = Calendar { id: format!("{name}@demo"), name, color: [0x00, 0x96, 0x88], writable: true, owner: true, selected: true, time_zone: tz, ..Default::default() };
                    self.calendars.push(new);
                    sort_calendars(&mut self.calendars);
                    return self.notify("Calendar created".into());
                }
                let known: Vec<String> = self.calendars.iter().map(|c| c.id.clone()).collect();
                let again = AtomicBool::new(false);
                self.change(vec![LIST.into()], move |api| {
                    // (when only the answer got lost, it's there: don't make a second one)
                    let there = || api.calendars().map(|list| list.iter().any(|c| c.owner && c.name == name && !known.contains(&c.id)));
                    let r = match if again.swap(true, Ordering::Relaxed) { there() } else { Ok(false) } {
                        Ok(true) => Ok(()),
                        Ok(false) => api.create_calendar(&name, tz.as_deref()),
                        Err(e) => Err(e),
                    };
                    Msg::CalendarsChanged(r.map(|_| "Calendar created".into()))
                });
            }
            CalAsk::Subscribe { id } => {
                let Some(id) = calendar_id(id) else { return };
                if let Some(c) = self.cal(&id) {
                    let name = c.name.clone();
                    self.show_calendar(&id);
                    return self.notify(format!("{name} is in your list already"));
                }
                // (what it's called is known once Google has added it)
                let new = Calendar { id, selected: true, ..Default::default() };
                self.change(vec![LIST.into()], move |api| {
                    Msg::CalendarsChanged(match api.subscribe(&new) {
                        Ok(()) => Ok("Calendar added".into()),
                        Err(e) if matches!(status_of(&e), 403 | 404) => Ok(format!("There's no calendar {} that's shared with you.", new.id)),
                        Err(e) => Err(e),
                    })
                });
            }
            CalAsk::Rename { id, name } => {
                if self.cal(id).is_some_and(|c| c.name != name.trim()) {
                    self.change_calendar(CalChange::Name(id.clone(), name.trim().into()), "Calendar renamed");
                }
            }
            CalAsk::Reminders { id, list } => {
                if self.cal(id).is_some_and(|c| c.default_reminders != *list) {
                    self.change_calendar(CalChange::Reminders(id.clone(), list.clone()), "Default notifications changed");
                }
            }
            CalAsk::Delete { id } => {
                let id = id.clone();
                self.calendars.retain(|c| c.id != id);
                self.buckets.retain(|(c, _), _| *c != id);
                self.popup = None;
                self.forget_undo();
                self.notify("Calendar deleted".into());
                self.change(vec![LIST.into(), id.clone()], move |api| Msg::CalendarsChanged(api.delete_calendar(&id).map(|_| String::new())));
            }
        }
    }
}

/// The primary one first, then your own, then the rest, alphabetically. (Birthdays and tasks at the
/// end.)
pub fn sort_calendars(v: &mut [Calendar]) {
    v.sort_by_cached_key(|c| (c.id == TASKS_CAL, c.id == BIRTHDAYS_CAL, !c.primary, !c.writable, c.name.to_lowercase()));
}

/// A calendar's ID from what was typed or pasted: that ID (or an email address), or one of Google's
/// links to a calendar.
fn calendar_id(text: &str) -> Option<String> {
    let t = text.trim();
    let id = if t.contains("://") {
        if !t.contains("calendar.google.com/") && !t.contains("google.com/calendar/") {
            return None;
        }
        let after = |mark: &str| t.split_once(mark).and_then(|(_, r)| r.split(['&', '/', '#', '?']).next());
        let id = auth::dec(after("src=").or_else(|| after("/ical/")).or_else(|| after("cid="))?);
        if id.contains('@') { id } else { String::from_utf8(base64(&id)?).ok()? }
    } else {
        t.to_string()
    };
    let (name, host) = id.split_once('@')?;
    (!name.is_empty() && host.contains('.') && !id.contains(|c: char| c.is_whitespace() || c.is_control() || c == '/')).then_some(id)
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let (mut bits, mut n, mut out) = (0u32, 0, vec![]);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        (bits, n) = ((bits << 6 | v as u32) & 0xffff, n + 6);
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_links() {
        let id = |t: &str| calendar_id(t).unwrap_or_default();
        assert_eq!(id(" friend@example.com "), "friend@example.com");
        assert_eq!(id("en.usa#holiday@group.v.calendar.google.com"), "en.usa#holiday@group.v.calendar.google.com");
        assert_eq!(id("https://calendar.google.com/calendar/embed?src=friend%40example.com&ctz=Asia%2FJerusalem"), "friend@example.com");
        assert_eq!(id("https://calendar.google.com/calendar/ical/en.usa%23holiday%40group.v.calendar.google.com/public/basic.ics"), "en.usa#holiday@group.v.calendar.google.com");
        assert_eq!(id("https://calendar.google.com/calendar/u/0?cid=ZnJpZW5kQGV4YW1wbGUuY29t"), "friend@example.com");
        for bad in ["", "friend", "@", "a@b", "two words@example.com", "https://example.com/calendar.ics", "https://example.com/?src=a%40b.com", "https://calendar.google.com/calendar/u/0/r"] {
            assert_eq!(id(bad), "", "{bad}");
        }
    }

    #[test]
    fn in_order() {
        let c = |id: &str, primary: bool, writable: bool| Calendar { id: id.into(), name: id.into(), primary, writable, ..Default::default() };
        let mut v = vec![c(TASKS_CAL, false, false), c(BIRTHDAYS_CAL, false, false), c("b", false, false), c("Z", false, true), c("a", false, true), c("me", true, true)];
        sort_calendars(&mut v);
        assert_eq!(v.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["me", "a", "Z", "b", BIRTHDAYS_CAL, TASKS_CAL]);
    }
}
