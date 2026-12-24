//! Hebrew calendar dates, for the "alternate calendar" setting (like Google Calendar's).
//! Arithmetic from Reingold & Dershowitz, *Calendrical Calculations*. Months count from
//! Nisan = 1; Tishrei = 7 starts the year; Adar II = 13 exists only in leap years.

use chrono::{Datelike, NaiveDate};

/// Fixed day number (R.D.) of 1 Tishrei, year 1.
const EPOCH: i64 = -1_373_427;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HebDate {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

fn leap(y: i64) -> bool {
    (7 * y + 1).rem_euclid(19) < 7
}

fn last_month(y: i64) -> u32 {
    if leap(y) { 13 } else { 12 }
}

fn elapsed_days(y: i64) -> i64 {
    let months = (235 * y - 234).div_euclid(19);
    let parts = 12084 + 13753 * months;
    let days = 29 * months + parts.div_euclid(25920);
    if (3 * (days + 1)).rem_euclid(7) < 3 { days + 1 } else { days }
}

fn year_delay(y: i64) -> i64 {
    let (a, b, c) = (elapsed_days(y - 1), elapsed_days(y), elapsed_days(y + 1));
    if c - b == 356 {
        2
    } else if b - a == 382 {
        1
    } else {
        0
    }
}

fn new_year(y: i64) -> i64 {
    EPOCH + elapsed_days(y) + year_delay(y)
}

fn year_len(y: i64) -> i64 {
    new_year(y + 1) - new_year(y)
}

fn month_len(m: u32, y: i64) -> i64 {
    let len = year_len(y);
    match m {
        2 | 4 | 6 | 10 | 13 => 29,
        12 if !leap(y) => 29,
        8 if len % 10 != 5 => 29, // Cheshvan is long only in 355/385-day years
        9 if len % 10 == 3 => 29, // Kislev is short in 353/383-day years
        _ => 30,
    }
}

fn fixed(y: i64, m: u32, d: u32) -> i64 {
    let mut days = new_year(y) + d as i64 - 1;
    if m < 7 {
        days += (7..=last_month(y)).map(|k| month_len(k, y)).sum::<i64>();
        days += (1..m).map(|k| month_len(k, y)).sum::<i64>();
    } else {
        days += (7..m).map(|k| month_len(k, y)).sum::<i64>();
    }
    days
}

pub fn from_gregorian(g: NaiveDate) -> HebDate {
    let date = g.num_days_from_ce() as i64;
    let approx = ((date - EPOCH) as f64 / (35_975_351.0 / 98_496.0)).floor() as i64 + 1;
    // the estimate can be a year early or late
    let mut year = approx - 1;
    while new_year(year + 1) <= date {
        year += 1;
    }
    let start = if date < fixed(year, 1, 1) { 7 } else { 1 };
    let mut month = start;
    while date > fixed(year, month, month_len(month, year) as u32) {
        month = if month == last_month(year) { 1 } else { month + 1 };
    }
    let day = (date - fixed(year, month, 1) + 1) as u32;
    HebDate { year, month, day }
}

const NAMES_EN: [&str; 13] = ["Nisan", "Iyar", "Sivan", "Tamuz", "Av", "Elul", "Tishrei", "Cheshvan", "Kislev", "Tevet", "Shevat", "Adar", "Adar II"];
const NAMES_HE: [&str; 13] = ["ניסן", "אייר", "סיוון", "תמוז", "אב", "אלול", "תשרי", "חשוון", "כסלו", "טבת", "שבט", "אדר", "אדר ב׳"];

impl HebDate {
    pub fn month_name(&self, hebrew: bool) -> &'static str {
        let leap = leap(self.year);
        match (self.month, hebrew) {
            (12, false) if leap => "Adar I",
            (12, true) if leap => "אדר א׳",
            (m, false) => NAMES_EN[m as usize - 1],
            (m, true) => NAMES_HE[m as usize - 1],
        }
    }

    /// The day alone ("24" or "כ״ד").
    pub fn day_text(&self, hebrew: bool) -> String {
        if hebrew { gematria(self.day as i64) } else { self.day.to_string() }
    }

    /// Day and month: "24 Kislev" / "כ״ד כסלו".
    pub fn short(&self, hebrew: bool) -> String {
        format!("{} {}", self.day_text(hebrew), self.month_name(hebrew))
    }

    /// With the year: "24 Kislev 5787" / "כ״ד כסלו תשפ״ז".
    pub fn long(&self, hebrew: bool) -> String {
        if hebrew { format!("{} {}", self.short(true), gematria(self.year % 1000)) } else { format!("{} {}", self.short(false), self.year) }
    }
}

/// A number in Hebrew letters with geresh / gershayim (15 and 16 as ט״ו, ט״ז).
pub fn gematria(mut n: i64) -> String {
    let mut s = String::new();
    for (v, c) in [(400, 'ת'), (300, 'ש'), (200, 'ר'), (100, 'ק')] {
        while n >= v {
            s.push(c);
            n -= v;
        }
    }
    match n {
        15 => s.push_str("טו"),
        16 => s.push_str("טז"),
        _ => {
            const TENS: [char; 9] = ['י', 'כ', 'ל', 'מ', 'נ', 'ס', 'ע', 'פ', 'צ'];
            const ONES: [char; 9] = ['א', 'ב', 'ג', 'ד', 'ה', 'ו', 'ז', 'ח', 'ט'];
            if n >= 10 {
                s.push(TENS[(n / 10 - 1) as usize]);
            }
            if n % 10 > 0 {
                s.push(ONES[(n % 10 - 1) as usize]);
            }
        }
    }
    let chars: Vec<char> = s.chars().collect();
    match chars.len() {
        0 => String::new(),
        1 => format!("{s}׳"),
        k => {
            let head: String = chars[..k - 1].iter().collect();
            format!("{head}״{}", chars[k - 1])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heb(y: i32, m: u32, d: u32) -> HebDate {
        from_gregorian(NaiveDate::from_ymd_opt(y, m, d).unwrap())
    }

    #[test]
    fn known_dates() {
        assert_eq!(heb(2026, 9, 12), HebDate { year: 5787, month: 7, day: 1 }); // Rosh Hashanah
        assert_eq!(heb(2025, 9, 23), HebDate { year: 5786, month: 7, day: 1 });
        assert_eq!(heb(2024, 4, 23), HebDate { year: 5784, month: 1, day: 15 }); // Passover
        assert_eq!(heb(2026, 12, 5), HebDate { year: 5787, month: 9, day: 25 }); // Hanukkah
        assert_eq!(heb(2024, 3, 24), HebDate { year: 5784, month: 13, day: 14 }); // Purim, leap year
        assert_eq!(heb(2000, 1, 1), HebDate { year: 5760, month: 10, day: 23 });
    }

    #[test]
    fn every_day_follows_the_last() {
        let mut d = NaiveDate::from_ymd_opt(2019, 1, 1).unwrap();
        let mut prev = from_gregorian(d);
        for _ in 0..4000 {
            d = d.succ_opt().unwrap();
            let h = from_gregorian(d);
            assert!(h.day == prev.day + 1 || (h.day == 1 && prev.day >= 29), "{prev:?} -> {h:?}");
            prev = h;
        }
    }

    #[test]
    fn letters() {
        assert_eq!(gematria(15), "ט״ו");
        assert_eq!(gematria(24), "כ״ד");
        assert_eq!(gematria(1), "א׳");
        assert_eq!(gematria(787), "תשפ״ז");
        assert_eq!(heb(2026, 12, 24).long(true), "י״ד טבת תשפ״ז");
    }
}
