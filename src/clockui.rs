//! World clock, secondary time zone and alternate (Hebrew) dates, like Google Calendar's
//! settings of the same names.

use crate::app::App;
use crate::config::AltCalendar;
use crate::hebcal;
use crate::theme::{bold, font, icon};
use crate::tz;
use chrono::{Local, NaiveDate, Utc};
use egui::{self, Align2, ComboBox, RichText, Sense, vec2};

impl App {
    /// The date in the alternate calendar, if one is chosen: "כ״ד כסלו" or "24 Kislev",
    /// with the year when `long`.
    pub fn alt_date(&self, d: NaiveDate, long: bool) -> Option<String> {
        let hebrew = match self.settings.alt_calendar {
            AltCalendar::Off => return None,
            AltCalendar::Hebrew => true,
            AltCalendar::HebrewLatin => false,
        };
        let h = hebcal::from_gregorian(d);
        Some(if long { h.long(hebrew) } else { h.short(hebrew) })
    }

    /// Just the day of the alternate date ("כ״ד" / "24"), or the month's name on its first day.
    pub fn alt_day(&self, d: NaiveDate) -> Option<String> {
        let hebrew = self.settings.alt_calendar == AltCalendar::Hebrew;
        self.alt_date(d, false)?;
        let h = hebcal::from_gregorian(d);
        Some(if h.day == 1 { h.short(hebrew) } else { h.day_text(hebrew) })
    }

    /// The secondary time zone and how many minutes it is ahead of this PC's time on `day`.
    pub fn second_zone(&self, day: NaiveDate) -> Option<(&'static tz::Zone, i64)> {
        let z = tz::find(self.settings.second_tz.as_deref()?)?;
        let noon = crate::model::local_at(day, 12 * 60);
        let here = noon.offset().local_minus_utc() as i64 / 60;
        Some((z, z.offset_at(noon.with_timezone(&Utc)) - here))
    }

    /// Settings → General → Time zones. Returns true when something changed.
    pub fn time_zone_settings(&mut self, ui: &mut egui::Ui) -> bool {
        let pal = self.pal;
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Secondary time zone");
            let mut pick = self.settings.second_tz.clone();
            let shown = pick.as_deref().and_then(tz::find).map_or_else(|| "None".to_string(), |z| z.display.clone());
            ComboBox::from_id_salt("tz2").selected_text(shown).width(300.0).height(340.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut pick, None, "None");
                for z in tz::zones() {
                    ui.selectable_value(&mut pick, Some(z.key.clone()), &z.display);
                }
            });
            if pick != self.settings.second_tz {
                self.settings.second_tz = pick;
                changed = true;
            }
        });
        ui.label(RichText::new("Shown as a second column of hours in the day and week views.").size(12.0).color(pal.dim));
        ui.add_space(6.0);
        ui.label("World clock");
        let mut remove = None;
        for (i, key) in self.settings.world_clock.iter().enumerate() {
            ui.horizontal(|ui| {
                let name = tz::find(key).map_or(key.as_str(), |z| z.display.as_str());
                ui.label(RichText::new(name).size(13.0));
                if ui.small_button(icon::DELETE).on_hover_text("Remove").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.settings.world_clock.remove(i);
            changed = true;
        }
        let mut add: Option<String> = None;
        ComboBox::from_id_salt("tz_add").selected_text(format!("{}  Add a time zone", icon::ADD)).width(300.0).height(340.0).show_ui(ui, |ui| {
            for z in tz::zones().iter().filter(|z| !self.settings.world_clock.contains(&z.key)) {
                if ui.selectable_label(false, &z.display).clicked() {
                    add = Some(z.key.clone());
                }
            }
        });
        if let Some(k) = add {
            self.settings.world_clock.push(k);
            changed = true;
        }
        ui.label(RichText::new("The times show in the sidebar.").size(12.0).color(pal.dim));
        changed
    }

    /// The world clock in the sidebar: each chosen zone's name and current time.
    pub fn world_clock_ui(&mut self, ui: &mut egui::Ui) {
        if self.settings.world_clock.is_empty() {
            return;
        }
        let pal = self.pal;
        let h24 = self.settings.use_24h;
        ui.label(RichText::new("World clock").font(bold(14.0)).color(pal.text));
        ui.add_space(2.0);
        let now = Utc::now();
        let today = Local::now().date_naive();
        for key in &self.settings.world_clock {
            let Some(z) = tz::find(key) else { continue };
            let t = z.local(now);
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
            let p = ui.painter();
            let mut when = crate::model::fmt_minutes((t.time().signed_duration_since(chrono::NaiveTime::MIN).num_minutes()) as u32, h24);
            let day = t.date();
            if day != today {
                when = format!("{when} {}", day.format("%a"));
            }
            let w = p.text(r.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, &when, font(13.0), pal.text).width();
            let name_r = egui::Rect::from_min_max(r.min + vec2(6.0, 0.0), egui::pos2(r.right() - w - 16.0, r.bottom()));
            let g = p.layout(z.name().to_string(), font(13.0), pal.dim, name_r.width().max(10.0));
            let g = if g.rows.len() > 1 {
                // too long for the sidebar: cut it
                let mut job = egui::text::LayoutJob::single_section(z.name().to_string(), egui::TextFormat::simple(font(13.0), pal.dim));
                job.wrap = egui::text::TextWrapping::truncate_at_width(name_r.width().max(10.0));
                p.layout_job(job)
            } else {
                g
            };
            p.galley(egui::pos2(name_r.left(), r.center().y - g.size().y / 2.0), g, pal.dim);
            let off = z.offset_at(now) - Local::now().offset().local_minus_utc() as i64 / 60;
            let diff = match off {
                0 => "Same time as here".to_string(),
                o if o % 60 == 0 => format!("{:+} h from here", o / 60),
                o => format!("{:+}:{:02} h from here", o / 60, (o % 60).abs()),
            };
            resp.on_hover_text(format!("{}\n{diff}", z.display));
        }
        // keep the minutes current
        let secs = 60 - (now.timestamp() % 60) as u64;
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(secs));
        ui.add_space(12.0);
    }
}
