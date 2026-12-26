//! Times and days typed by hand, and the box to type a time in.

use crate::editor::just_opened;
use crate::model::*;
use crate::theme::font;
use chrono::{Datelike, Duration, NaiveDate, Weekday};
use egui::text::{CCursor, CCursorRange};
use egui::{Align, Key, Margin, Modifiers, Popup, PopupCloseBehavior, ScrollArea, TextEdit, Ui, vec2};

/// Reads a time: "9", "930", "9:30", "21.30", "9 pm". On a 12-hour clock a bare "9" is in the
/// same half of the day as `near`.
pub fn read_time(text: &str, near: u32, h24: bool) -> Option<u32> {
    let t = text.trim().to_lowercase();
    match t.as_str() {
        "noon" => return Some(12 * 60),
        "midnight" => return Some(0),
        _ => {}
    }
    let end = t.trim_end_matches(['.', 'm']).trim_end();
    let (t, half) = match end.chars().last()? {
        'a' => (end[..end.len() - 1].trim_end(), Some(false)),
        'p' => (end[..end.len() - 1].trim_end(), Some(true)),
        _ => (t.as_str(), None),
    };
    let parts: Vec<&str> = t.split([':', '.', ',', ' ', 'h']).filter(|x| !x.is_empty()).collect();
    if !parts.iter().all(|x| x.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let (h, m): (u32, u32) = match parts[..] {
        [h, m] if m.len() <= 2 => (h.parse().ok()?, m.parse().ok()?),
        [x] if x.len() <= 2 => (x.parse().ok()?, 0),
        [x] if x.len() <= 4 => (x[..x.len() - 2].parse().ok()?, x[x.len() - 2..].parse().ok()?),
        _ => return None,
    };
    let of = |pm: bool| h % 12 + if pm { 12 } else { 0 };
    let h = match half {
        Some(pm) => Some(of(pm)).filter(|_| (1..=12).contains(&h))?,
        None if !h24 && (1..=12).contains(&h) => of(near >= 12 * 60),
        None if h == 24 && m == 0 => 0,
        None => h,
    };
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn weekday(w: &str) -> Option<Weekday> {
    let hebrew = ["שני", "שלישי", "רביעי", "חמישי", "שישי", "שבת", "ראשון"];
    let days = [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri, Weekday::Sat, Weekday::Sun];
    let i = hebrew.iter().position(|d| *d == w || w.strip_prefix('ב') == Some(d));
    let i = i.or_else(|| ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"].iter().position(|d| w.len() >= 3 && d.starts_with(w)));
    i.map(|i| days[i])
}

fn month(w: &str) -> Option<u32> {
    let hebrew = ["ינואר", "פברואר", "מרץ", "אפריל", "מאי", "יוני", "יולי", "אוגוסט", "ספטמבר", "אוקטובר", "נובמבר", "דצמבר"];
    let english = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    let i = hebrew.iter().position(|m| *m == w || w.strip_prefix('ב') == Some(m));
    i.or_else(|| english.iter().position(|m| w.len() >= 3 && m.starts_with(w))).or((w == "sept").then_some(8)).map(|i| i as u32 + 1)
}

/// Reads a day: "25/12", "25.12.27", "dec 25", "2027-01-05", "tomorrow", "monday", "+3",
/// "in 2 weeks", "מחר". Without a year it's the next one (or one that has just been).
pub fn read_day(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let t = text.trim().to_lowercase();
    let days = |n: i64| today.checked_add_signed(Duration::try_days(n)?);
    match t.as_str() {
        "today" | "now" | "היום" => return Some(today),
        "tomorrow" | "tmrw" | "מחר" => return days(1),
        "yesterday" | "אתמול" => return days(-1),
        "next week" | "שבוע הבא" => return days(7),
        "last week" => return days(-7),
        "next month" | "חודש הבא" => return Some(add_months(today, 1)),
        "last month" => return Some(add_months(today, -1)),
        "next year" => return Some(add_months(today, 12)),
        "last year" => return Some(add_months(today, -12)),
        _ => {}
    }
    // "25dec", "3 weeks", "2027-01-05": numbers and words, whatever is between them
    let (mut nums, mut words): (Vec<&str>, Vec<&str>) = (vec![], vec![]);
    let mut rest = t.as_str();
    while let Some(c) = rest.chars().next() {
        let same: fn(char) -> bool = if c.is_ascii_digit() { |c| c.is_ascii_digit() } else { char::is_alphabetic };
        let n = rest.find(|c| !same(c)).unwrap_or(rest.len());
        if n == 0 {
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if c.is_ascii_digit() { nums.push(&rest[..n]) } else { words.push(&rest[..n]) }
        rest = &rest[n..];
    }
    let n: Vec<i64> = nums.iter().map(|x| x.parse().ok()).collect::<Option<_>>()?;

    // from today on
    let back = t.starts_with('-') || words.contains(&"ago");
    if t.starts_with(['+', '-']) || back || words.first() == Some(&"in") {
        let [n] = n[..] else { return None };
        let n = if back { -n } else { n };
        let unit = words.iter().find(|w| !matches!(**w, "in" | "ago")).copied().unwrap_or("d");
        return match unit {
            "d" | "day" | "days" => days(n),
            "w" | "week" | "weeks" => days(n.checked_mul(7)?),
            "m" | "month" | "months" => (n.abs() < 2400).then(|| add_months(today, n as i32)),
            "y" | "year" | "years" => (n.abs() < 200).then(|| add_months(today, n as i32 * 12)),
            _ => None,
        };
    }

    words.retain(|w| !matches!(*w, "of" | "the" | "on" | "st" | "nd" | "rd" | "th" | "יום" | "ב" | "next" | "this"));
    let year = |y: i64| match y {
        0..=99 => Some(2000 + y as i32),
        1900..=2200 => Some(y as i32),
        _ => None,
    };
    let ymd = |y: i64, m: i64, d: i64| NaiveDate::from_ymd_opt(year(y)?, u32::try_from(m).ok()?, u32::try_from(d).ok()?);
    // the next one, unless it was in the last two months
    let near = |m: i64, d: i64| (-1..=5).filter_map(|k| ymd((today.year() + k) as i64, m, d)).find(|x| (*x - today).num_days() >= -60);
    let dm = |d: i64, m: i64| if m > 12 { (m, d) } else { (d, m) };

    if let [w] = words[..] {
        if let (Some(w), []) = (weekday(w), &n[..]) {
            return (1..=7).find_map(|i| days(i).filter(|d| d.weekday() == w));
        }
        let m = month(w)? as i64;
        return match n[..] {
            [] => near(m, 1),
            [y] if y > 31 => ymd(y, m, 1),
            [d] => near(m, d),
            [a, b] if a > 31 => ymd(a, m, b),
            [d, y] => ymd(y, m, d),
            _ => None,
        };
    }
    if !words.is_empty() {
        return None;
    }
    match (&n[..], nums.first()?.len()) {
        (&[y, m, d], 4) => ymd(y, m, d),
        (&[d, m, y], _) => {
            let (d, m) = dm(d, m);
            ymd(y, m, d)
        }
        (&[y, m], 4) => ymd(y, m, 1),
        (&[m, y], _) if y > 31 => ymd(y, m, 1),
        (&[d, m], _) => {
            let (d, m) = dm(d, m);
            near(m, d)
        }
        (&[x], 8) => ymd(x / 10000, x / 100 % 100, x % 100).filter(|_| x >= 19_000_000).or_else(|| ymd(x % 10000, x / 10000 % 100, x / 1_000_000)),
        (&[y], 4) => ymd(y, 1, 1),
        // a day of this month, or the next
        (&[d], 1 | 2) => (0..3).filter_map(|k| add_months(month_start(ym_of(today)), k).with_day(d as u32)).find(|x| *x >= today),
        _ => None,
    }
}

#[derive(Clone, Default)]
struct Typing {
    text: String,
    /// The time it was before.
    was: u32,
    frame: u64,
}

/// A box with a time of day: type one ("9:05", "905", "9 pm"), take one from the list, or press
/// ↑ and ↓. With `after` the list begins there and says how long that takes. True if it changed.
pub fn time_box(ui: &mut Ui, salt: &str, v: &mut u32, after: Option<u32>, h24: bool) -> bool {
    let (id, ctx) = (ui.make_persistent_id(("time_box", salt)), ui.ctx().clone());
    let (list, select) = (id.with("list"), id.with("select"));
    let before = *v;
    let frame = ctx.cumulative_frame_nr();
    let fresh = Typing { text: fmt_minutes(*v, h24), was: *v, frame };
    let mut t = ctx.data(|d| d.get_temp::<Typing>(id)).filter(|t| t.frame + 1 >= frame).unwrap_or(fresh);
    let first = after.map_or(0, |a| a % 15);
    if ui.memory(|m| m.has_focus(id)) {
        let by = ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as i64 - i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as i64);
        if by != 0 {
            let now = *v as i64 - first as i64;
            let to = if by > 0 { now.div_euclid(15) + by } else { (now + 14).div_euclid(15) + by };
            *v = (to * 15 + first as i64).rem_euclid(24 * 60) as u32;
            t.text = fmt_minutes(*v, h24);
            Popup::open_id(&ctx, list);
        }
    }

    let edit = TextEdit::singleline(&mut t.text).id(id).font(font(14.0)).desired_width(if h24 { 60.0 } else { 80.0 }).margin(Margin::symmetric(10, 6)).align(egui::Align2::LEFT_CENTER).min_size(vec2(0.0, 30.0));
    let mut out = edit.show(ui);
    let resp = out.response.response.clone();
    if resp.changed() {
        *v = read_time(&t.text, t.was, h24).unwrap_or(t.was);
    }
    if resp.gained_focus() {
        ctx.data_mut(|d| d.insert_temp(select, true));
        Popup::open_id(&ctx, list);
    }
    // (once the button is up, or it would go on selecting with the mouse)
    if resp.has_focus() && !ui.input(|i| i.pointer.any_down()) && ctx.data_mut(|d| d.remove_temp::<bool>(select)).is_some() {
        out.state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(t.text.chars().count()))));
        out.state.clear_undoer(); // (what was typed here before is another time)
        out.state.store(&ctx, id);
        ctx.request_repaint();
    }
    if resp.has_focus() {
        t.frame = frame;
        ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    } else if resp.lost_focus() {
        let (esc, done) = ui.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter) || i.key_pressed(Key::Tab)));
        let esc = esc || crate::planui::typing_cancelled(&ctx);
        *v = if esc { t.was } else { read_time(&t.text, t.was, h24).unwrap_or(t.was) };
        ctx.data_mut(|d| d.remove_temp::<Typing>(id));
        if esc || done {
            Popup::close_id(&ctx, list);
        }
    }

    let times: Vec<u32> = match after {
        Some(a) => (1..96).map(|k| a + 15 * k).collect(),
        None => (0..96).map(|k| 15 * k).collect(),
    };
    let near = times.iter().copied().min_by_key(|m| (m % 1440).abs_diff(*v));
    let mut pick = None;
    Popup::from_response(&resp).id(list).open_memory(None).close_behavior(PopupCloseBehavior::CloseOnClickOutside).gap(4.0).show(|ui| {
        ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            ui.set_min_width(if after.is_some() { 190.0 } else { 84.0 });
            ui.spacing_mut().item_spacing.y = 2.0;
            let shown = ui.scope_id().with("shown");
            let moved = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default(shown), *v)) != *v;
            let jump = just_opened(ui) || moved;
            for m in times {
                let time = fmt_minutes(m % 1440, h24);
                let label = match after {
                    Some(a) => format!("{time}{}  ({})", if m >= 1440 { " next day" } else { "" }, fmt_duration((m - a) as i64)),
                    None => time,
                };
                let r = ui.selectable_label(near == Some(m), label);
                if jump && near == Some(m) {
                    ui.scroll_to_rect_animation(r.rect, Some(Align::Center), egui::style::ScrollAnimation::none());
                }
                if r.clicked() {
                    pick = Some(m % 1440);
                }
            }
        });
    });
    if let Some(m) = pick {
        *v = m;
        ctx.data_mut(|d| d.remove_temp::<Typing>(id));
        Popup::close_id(&ctx, list);
    }
    *v != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_typed_by_hand() {
        for (text, m) in [
            ("9", 9 * 60), ("09", 9 * 60), ("930", 570), ("0930", 570), ("9:30", 570), ("21.30", 1290), ("9 05", 545), ("9:5", 545), ("9h15", 555),
            ("2130", 1290), ("0", 0), ("00:00", 0), ("24:00", 0), ("9pm", 1260), ("9 PM", 1260), ("9:30 p.m.", 1290), ("12am", 0), ("12 pm", 720), ("8a", 480),
            ("noon", 720), ("midnight", 0), (" 10:07 ", 607),
        ] {
            assert_eq!(read_time(text, 0, true), Some(m), "{text}");
        }
        for bad in ["", "abc", "25", "9:75", "13pm", "0am", "12345", "9:30:10", "-3", "p", "a", "9x", ":", "שלוש"] {
            assert_eq!(read_time(bad, 0, true), None, "{bad}");
        }
        // on a 12-hour clock
        assert_eq!(read_time("3", 14 * 60, false), Some(15 * 60));
        assert_eq!(read_time("3", 9 * 60, false), Some(3 * 60));
        assert_eq!(read_time("12", 14 * 60, false), Some(12 * 60));
        assert_eq!(read_time("15", 9 * 60, false), Some(15 * 60));
        // what's shown can be read
        for m in 0..1440 {
            for h24 in [true, false] {
                assert_eq!(read_time(&fmt_minutes(m, h24), 0, h24), Some(m));
            }
        }
    }

    #[test]
    fn days_typed_by_hand() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = d(2026, 12, 24); // a Thursday
        for (text, day) in [
            ("today", d(2026, 12, 24)), ("Tomorrow", d(2026, 12, 25)), ("yesterday", d(2026, 12, 23)), ("מחר", d(2026, 12, 25)),
            ("+3", d(2026, 12, 27)), ("-1", d(2026, 12, 23)), ("+2w", d(2027, 1, 7)), ("in 3 days", d(2026, 12, 27)), ("2 weeks ago", d(2026, 12, 10)), ("in 1 month", d(2027, 1, 24)),
            ("monday", d(2026, 12, 28)), ("thu", d(2026, 12, 31)), ("next friday", d(2026, 12, 25)), ("יום ראשון", d(2026, 12, 27)), ("בשבת", d(2026, 12, 26)),
            ("25/12", d(2026, 12, 25)), ("5/1", d(2027, 1, 5)), ("1.11", d(2026, 11, 1)), ("1/10", d(2027, 10, 1)), ("12/25", d(2026, 12, 25)),
            ("25/12/2025", d(2025, 12, 25)), ("25.12.27", d(2027, 12, 25)), ("2027-01-05", d(2027, 1, 5)), ("2027/1/5", d(2027, 1, 5)), ("20270105", d(2027, 1, 5)), ("05012027", d(2027, 1, 5)),
            ("dec 25", d(2026, 12, 25)), ("25 Dec", d(2026, 12, 25)), ("25dec", d(2026, 12, 25)), ("December 25th, 2027", d(2027, 12, 25)), ("3rd of march", d(2027, 3, 3)),
            ("march", d(2027, 3, 1)), ("march 2028", d(2028, 3, 1)), ("2028 march 4", d(2028, 3, 4)), ("6/2028", d(2028, 6, 1)), ("2028-06", d(2028, 6, 1)), ("2028", d(2028, 1, 1)),
            ("25 בדצמבר", d(2026, 12, 25)), ("5 ינואר 2028", d(2028, 1, 5)), ("29 feb", d(2028, 2, 29)),
            ("25", d(2026, 12, 25)), ("5", d(2027, 1, 5)), ("31", d(2026, 12, 31)), ("next month", d(2027, 1, 24)),
        ] {
            assert_eq!(read_day(text, today), Some(day), "{text}");
        }
        for bad in ["", "abc", "32/13", "31/2/2027", "+", "+x", "0", "99", "123", "1/1/1", "12 foo", "dec dec", "in", "+99999999999", "-999999999", "9999999999999999999999"] {
            assert!(read_day(bad, today).is_none_or(|x| bad == "1/1/1" && x == d(2001, 1, 1)), "{bad}: {:?}", read_day(bad, today));
        }
    }
}
