//! Right-to-left text (Hebrew, Arabic) for egui.
//!
//! egui shapes text with harfrust, which guesses ONE direction per shaped run from its first
//! strong character, and it doesn't run the Unicode bidi algorithm. So a Hebrew word on its
//! own comes out right, but mixed lines ("פגישה עם Dan 12:30") don't.
//!
//! The fix: run the bidi algorithm ourselves, split each line into directional runs in visual
//! order, and give every run its own `LayoutJob` section. Then harfrust shapes each run with
//! the correct direction. RTL runs are passed in logical order (harfrust reverses them), and
//! RTL runs without RTL letters (spaces, punctuation) are reversed by hand.
//! Line wrapping happens *before* reordering, so wrapped Hebrew reads top-to-bottom correctly.

use egui::epaint::text::{ByteIndex, LayoutSection};
use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Color32, FontId, Galley, Painter, TextFormat};
use std::sync::Arc;
use unicode_bidi::BidiInfo;

fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

pub fn has_rtl(s: &str) -> bool {
    s.chars().any(is_rtl_char)
}

/// True if the first strong character is right-to-left.
pub fn starts_rtl(s: &str) -> bool {
    for c in s.chars() {
        if is_rtl_char(c) {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        c => c,
    }
}

/// Appends a section without merging it into the previous one. `LayoutJob::append` merges
/// sections with equal formats, which would glue the directional runs back into one shaping
/// run (whose direction harfrust would then guess wrongly).
fn push(job: &mut LayoutJob, s: &str, fmt: &TextFormat) {
    let start = job.text.len();
    job.text.push_str(s);
    job.sections.push(LayoutSection::new(ByteIndex(start)..ByteIndex(job.text.len()), fmt.clone()));
}

/// Appends a single line (no '\n') in visual order.
fn append_line(job: &mut LayoutJob, line: &str, fmt: &TextFormat, rtl: bool) {
    if line.is_empty() {
        return;
    }
    if !has_rtl(line) {
        push(job, line, fmt);
        return;
    }
    let base = if rtl { unicode_bidi::Level::rtl() } else { unicode_bidi::Level::ltr() };
    let info = BidiInfo::new(line, Some(base));
    let Some(para) = info.paragraphs.first() else {
        push(job, line, fmt);
        return;
    };
    let (levels, runs) = info.visual_runs(para, para.range.clone());
    for run in runs {
        let s = &line[run.clone()];
        if levels[run.start].is_rtl() && !has_rtl(s) {
            let rev: String = s.chars().rev().map(mirror).collect();
            push(job, &rev, fmt);
        } else {
            push(job, s, fmt);
        }
    }
}

/// Greedy word wrap on the *logical* text. Adds an ellipsis if cut.
fn wrap(p: &Painter, text: &str, font: &FontId, width: f32, max_rows: usize) -> Vec<String> {
    let measure = |s: &str| p.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    let mut lines: Vec<String> = vec![];
    let mut truncated = false;
    'outer: for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if line.is_empty() || measure(&cand) <= width {
                line = cand;
            } else {
                lines.push(std::mem::take(&mut line));
                if lines.len() >= max_rows {
                    truncated = true;
                    break 'outer;
                }
                line = word.to_string();
            }
        }
        lines.push(line);
        if lines.len() >= max_rows {
            truncated = text.split('\n').count() > lines.len() || truncated;
            break;
        }
    }
    lines.truncate(max_rows.max(1));
    if let Some(last) = lines.last_mut() {
        if truncated || measure(last) > width {
            let mut chars: Vec<char> = last.chars().collect();
            while !chars.is_empty() && measure(&format!("{}…", chars.iter().collect::<String>())) > width {
                chars.pop();
            }
            *last = format!("{}…", chars.iter().collect::<String>().trim_end());
        }
    }
    lines
}

/// Builds a layout job for `text`, wrapped to `width` and at most `max_rows` rows.
/// RTL paragraphs get right alignment (draw them at the right edge, see [`draw_x`]).
pub fn job(p: &Painter, text: &str, fmt: TextFormat, width: f32, max_rows: usize) -> LayoutJob {
    let mut job = LayoutJob::default();
    let max_rows = max_rows.max(1);
    if !has_rtl(text) {
        job.append(text, 0.0, fmt);
        job.wrap = TextWrapping {
            max_width: width.max(1.0),
            max_rows,
            break_anywhere: max_rows == 1,
            overflow_character: Some('…'),
        };
        return job;
    }
    let lines = wrap(p, text, &fmt.font_id, width.max(1.0), max_rows);
    // one base direction for the whole text, so wrapped rows keep the paragraph's direction
    let rtl = starts_rtl(text);
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            push(&mut job, "\n", &fmt);
        }
        append_line(&mut job, l, &fmt, rtl);
    }
    if rtl {
        job.halign = Align::RIGHT;
    }
    job.wrap.max_width = f32::INFINITY;
    job
}

pub fn galley(p: &Painter, text: &str, font: FontId, color: Color32, width: f32, max_rows: usize) -> Arc<Galley> {
    p.layout_job(job(p, text, TextFormat::simple(font, color), width, max_rows))
}

/// X coordinate to pass to `Painter::galley` so the text sits inside [left, right].
pub fn draw_x(g: &Galley, left: f32, right: f32) -> f32 {
    if g.job.halign == Align::RIGHT { right } else { left }
}

/// Visual runs of one line, left to right: (byte range in `line`, is right-to-left).
fn line_runs(line: &str, rtl: bool) -> Vec<(std::ops::Range<usize>, bool)> {
    if !has_rtl(line) {
        return vec![(0..line.len(), false)];
    }
    let base = if rtl { unicode_bidi::Level::rtl() } else { unicode_bidi::Level::ltr() };
    let info = BidiInfo::new(line, Some(base));
    let Some(para) = info.paragraphs.first() else {
        return vec![(0..line.len(), false)];
    };
    let (levels, runs) = info.visual_runs(para, para.range.clone());
    runs.into_iter().map(|r| { let l = levels[r.start].is_rtl(); (r, l) }).collect()
}

/// Galley for a `TextEdit` holding RTL text.
///
/// egui's text edit maps the cursor through `galley.rows[..].glyphs[i]` = the i-th *logical*
/// character. So: lay the text out in visual order (correct picture), then replace every row's
/// glyph list with one glyph per logical character whose x is where the cursor goes *before*
/// that character (its left edge for LTR, its right edge for RTL). RTL rows are right-aligned.
fn edit_galley(ui: &egui::Ui, text: &str, font: FontId, color: Color32, width: f32, multiline: bool) -> Arc<Galley> {
    let fmt = TextFormat::simple(font.clone(), color);
    if !has_rtl(text) {
        let mut job = LayoutJob::single_section(text.to_owned(), fmt);
        job.wrap.max_width = if multiline { width } else { f32::INFINITY };
        job.keep_trailing_whitespace = true;
        return ui.fonts_mut(|f| f.layout_job(job));
    }
    let width = if width.is_finite() && width > 1.0 { width } else { 0.0 };
    let measure = |s: &str| -> f32 {
        if s.is_empty() { 0.0 } else { ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font.clone(), color)).size().x }
    };

    // logical rows: (text, ends with '\n', right-to-left paragraph)
    let text_rtl = starts_rtl(text);
    let paras: Vec<&str> = text.split('\n').collect();
    let mut rows: Vec<(String, bool, bool)> = vec![];
    for (pi, para) in paras.iter().enumerate() {
        let strong = para.chars().any(|c| is_rtl_char(c) || c.is_alphabetic());
        let rtl = if strong { starts_rtl(para) } else { text_rtl };
        let mut pieces: Vec<String> = vec![];
        if multiline && width > 0.0 {
            let mut cur = String::new();
            for tok in para.split_inclusive(' ') {
                let cand = format!("{cur}{tok}");
                if cur.is_empty() || measure(cand.trim_end()) <= width {
                    cur = cand;
                } else {
                    pieces.push(std::mem::replace(&mut cur, tok.to_string()));
                }
            }
            pieces.push(cur);
        } else {
            pieces.push(para.to_string());
        }
        let n = pieces.len();
        let last_para = pi + 1 == paras.len();
        for (k, p) in pieces.into_iter().enumerate() {
            rows.push((p, k + 1 == n && !last_para, rtl));
        }
    }

    let mut job = LayoutJob::default();
    let mut all_runs = vec![];
    for (i, (t, _, rtl)) in rows.iter().enumerate() {
        if i > 0 {
            push(&mut job, "\n", &fmt);
        }
        let runs = line_runs(t, *rtl);
        for (r, is_rtl) in &runs {
            let s = &t[r.clone()];
            if *is_rtl && !has_rtl(s) {
                let rev: String = s.chars().rev().map(mirror).collect();
                push(&mut job, &rev, &fmt);
            } else {
                push(&mut job, s, &fmt);
            }
        }
        all_runs.push(runs);
    }
    job.wrap.max_width = f32::INFINITY;
    job.keep_trailing_whitespace = true;
    let visual = ui.fonts_mut(|f| f.layout_job(job));
    if visual.rows.len() != rows.len() {
        // shouldn't happen; fall back to plain logical layout
        let mut job = LayoutJob::single_section(text.to_owned(), fmt);
        job.wrap.max_width = if multiline { width.max(1.0) } else { f32::INFINITY };
        return ui.fonts_mut(|f| f.layout_job(job));
    }

    let mut g: Galley = (*visual).clone();
    let mut right = g.rect.right();
    for (i, (t, newline, rtl)) in rows.iter().enumerate() {
        let placed = &mut g.rows[i];
        let content_w = placed.row.size.x;
        let byte_to_char: Vec<usize> = {
            let mut v = vec![0; t.len() + 1];
            for (ci, (bi, _)) in t.char_indices().enumerate() {
                v[bi] = ci;
            }
            v
        };
        let n = t.chars().count();
        let mut geo = vec![(0.0f32, 0.0f32, false); n];
        let mut x = 0.0;
        for (r, is_rtl) in &all_runs[i] {
            let s = &t[r.clone()];
            let run_w = measure(s);
            let ws: Vec<f32> = s.chars().map(|c| measure(&c.to_string())).collect();
            let sum: f32 = ws.iter().sum();
            let k = if sum > 0.0 { run_w / sum } else { 1.0 };
            let first = byte_to_char[r.start];
            let mut acc = 0.0;
            for (j, w) in ws.iter().enumerate() {
                let w = w * k;
                let left = if *is_rtl { x + run_w - acc - w } else { x + acc };
                geo[first + j] = (left, w, *is_rtl);
                acc += w;
            }
            x += run_w;
        }
        let scale = if x > 0.0 { content_w / x } else { 1.0 };
        let off = if *rtl && width > content_w { width - content_w } else { 0.0 };
        placed.pos.x += off;
        right = right.max(placed.pos.x + content_w);
        placed.ends_with_newline = *newline;
        let row = Arc::make_mut(&mut placed.row);
        if let Some(template) = row.glyphs.first().copied() {
            let vend = row.visuals.glyph_vertex_range.end as u32;
            row.glyphs = geo
                .iter()
                .zip(t.chars())
                .map(|(&(l, w, r), c)| {
                    let mut gl = template;
                    gl.chr = c;
                    gl.pos.x = if r { (l + w) * scale } else { l * scale };
                    gl.advance_width = w * scale;
                    gl.first_vertex = vend;
                    gl
                })
                .collect();
        } else {
            row.glyphs.clear();
        }
        // x_offset(end of row) is `size.x`: the logical end of an RTL row is its left edge
        if *rtl {
            row.size.x = 0.0;
        }
    }
    g.rect.max.x = right.max(width);
    g.rect.min.x = g.rect.min.x.min(0.0);
    g.mesh_bounds = g.mesh_bounds.union(g.rect);
    g.job = Arc::new(LayoutJob::single_section(text.to_owned(), fmt));
    Arc::new(g)
}

/// A `TextEdit::layouter` that shows mixed Hebrew/English correctly (see [`edit_galley`]).
pub fn layouter(font: FontId, multiline: bool) -> impl FnMut(&egui::Ui, &dyn egui::TextBuffer, f32) -> Arc<Galley> {
    move |ui, buf, w| {
        let color = ui.visuals().text_color();
        edit_galley(ui, buf.as_str(), font.clone(), color, w, multiline)
    }
}

/// Cursor index (in chars) closest to `p` (galley coordinates).
fn cursor_at(g: &Galley, p: egui::Vec2) -> usize {
    let mut base = 0;
    let mut best = (f32::INFINITY, 0usize);
    for row in &g.rows {
        let n = row.glyphs.len();
        let (top, bottom) = (row.pos.y, row.pos.y + row.size.y);
        let dy = if p.y < top { top - p.y } else if p.y > bottom { p.y - bottom } else { 0.0 };
        for k in 0..=n {
            let x = row.pos.x + row.x_offset(egui::epaint::text::CharIndex(k));
            let d = dy * 1000.0 + (x - p.x).abs();
            if d < best.0 {
                best = (d, base + k);
            }
        }
        base += n + usize::from(row.ends_with_newline);
    }
    best.1
}

/// A text box that handles Hebrew / mixed text: shows it in the right order, places the cursor
/// where you click, and makes ←/→ move visually in right-to-left text.
pub fn text_edit(
    ui: &mut egui::Ui,
    text: &mut String,
    font: FontId,
    multiline: bool,
    salt: &str,
    cfg: impl FnOnce(egui::TextEdit) -> egui::TextEdit,
) -> egui::Response {
    let id = ui.make_persistent_id(("bidi_edit", salt));
    if starts_rtl(text) && ui.memory(|m| m.has_focus(id)) {
        ui.input_mut(|i| {
            for e in &mut i.events {
                if let egui::Event::Key { key, .. } = e {
                    *key = match *key {
                        egui::Key::ArrowLeft => egui::Key::ArrowRight,
                        egui::Key::ArrowRight => egui::Key::ArrowLeft,
                        k => k,
                    };
                }
            }
        });
    }
    let pressed = ui.input(|i| i.pointer.any_pressed());
    let mut lay = layouter(font.clone(), multiline);
    let te = if multiline { egui::TextEdit::multiline(text) } else { egui::TextEdit::singleline(text) };
    let out = cfg(te.id(id).font(font).layouter(&mut lay)).show(ui);
    if pressed && out.response.response.is_pointer_button_down_on() && has_rtl(&out.galley.job.text) {
        if let Some(p) = out.response.response.interact_pointer_pos() {
            let idx = cursor_at(&out.galley, p - out.galley_pos);
            let mut st = out.state.clone();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(idx))));
            st.store(ui.ctx(), id);
            ui.ctx().request_repaint();
        }
    }
    out.response.response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(line: &str, rtl: bool) -> Vec<String> {
        let mut job = LayoutJob::default();
        append_line(&mut job, line, &TextFormat::default(), rtl);
        job.sections.iter().map(|s| job.text[s.byte_range.start.0..s.byte_range.end.0].to_string()).collect()
    }

    #[test]
    fn mixed_runs_stay_separate_and_visual() {
        // RTL paragraph: visual left-to-right is "12:30", " בשעה ", "Dan", " פגישה עם" (each RTL
        // run logical; the shaper reverses it)
        let r = runs("פגישה עם Dan בשעה 12:30", true);
        assert_eq!(r, vec!["12:30", " בשעה ", "Dan", "פגישה עם "]);
        // LTR paragraph with a Hebrew word inside
        let r = runs("Lunch at בית קפה today", false);
        assert_eq!(r, vec!["Lunch at ", "בית קפה", " today"]);
        assert_eq!(runs("plain", false), vec!["plain"]);
    }
}
