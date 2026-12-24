//! A tiny CPU rasterizer for egui meshes.
//!
//! egui already anti-aliases by "feathering" (thin translucent triangles along edges), so a
//! plain point-sampled triangle filler with premultiplied-alpha blending gives the same result
//! as the GPU renderer. Rendering on the CPU means no OpenGL/DirectX driver is ever loaded,
//! which is where most of the memory of a typical GPU-backed UI goes.
//!
//! Two things keep it quick on big windows: only the part that differs from the last picture is
//! drawn again (`Canvas`), and that part is split into strips drawn on several threads.

use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive, Vertex};
use egui::{ImageData, TextureId};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub struct Texture {
    w: usize,
    h: usize,
    /// premultiplied sRGBA
    px: Vec<[u8; 4]>,
}

#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

impl Textures {
    pub fn set(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(img) = &delta.image;
        let [w, h] = img.resolution();
        let src = img.pixels().iter().map(|c| c.to_array());
        match delta.pos {
            None => {
                self.map.insert(id, Texture { w, h, px: src.collect() });
            }
            Some([x0, y0]) => {
                let Some(t) = self.map.get_mut(&id) else { return };
                let src: Vec<[u8; 4]> = src.collect();
                for y in 0..h {
                    let dy = y0 + y;
                    if dy >= t.h {
                        break;
                    }
                    let n = w.min(t.w.saturating_sub(x0));
                    let d = dy * t.w + x0;
                    t.px[d..d + n].copy_from_slice(&src[y * w..y * w + n]);
                }
            }
        }
    }

    pub fn free(&mut self, id: TextureId) {
        self.map.remove(&id);
    }
}

pub struct Target<'a> {
    pub buf: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

/// A rectangle in pixels: left, top, right, bottom (the last two are just outside it).
pub type Area = [usize; 4];

fn is_empty(a: Area) -> bool {
    a[0] >= a[2] || a[1] >= a[3]
}

fn both(a: Area, b: Area) -> Area {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

fn around(a: Area, b: Area) -> Area {
    if is_empty(a) {
        b
    } else if is_empty(b) {
        a
    } else {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    }
}

fn clip_of(p: &ClippedPrimitive, ppp: f32, w: usize, h: usize) -> Area {
    let px = |v: f32, max: usize| ((v * ppp).round().max(0.0) as usize).min(max);
    let r = p.clip_rect;
    [px(r.min.x, w), px(r.min.y, h), px(r.max.x, w), px(r.max.y, h)]
}

/// Remembers what the last picture was made of, to find what changed since.
#[derive(Default)]
pub struct Canvas {
    /// For each piece of the picture: a hash of it and the pixels it covers.
    last: Vec<(u64, Area)>,
    size: (usize, usize),
    ppp: f32,
}

impl Canvas {
    /// The part of the picture that differs from the last one (None: nothing does).
    /// `all`: the last picture is gone, so everything has to be drawn.
    pub fn changed(&mut self, prims: &[ClippedPrimitive], ppp: f32, w: usize, h: usize, all: bool) -> Option<Area> {
        let now: Vec<(u64, Area)> = prims.iter().map(|p| fingerprint(p, ppp, w, h)).collect();
        let all = all || self.size != (w, h) || self.ppp != ppp;
        let old = std::mem::replace(&mut self.last, now);
        (self.size, self.ppp) = ((w, h), ppp);
        let new = &self.last;
        if all {
            return Some([0, 0, w, h]);
        }
        // the same pieces at the start and at the end…
        let first = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let tail = old[first..].iter().rev().zip(new[first..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[first..old.len() - tail], &new[first..new.len() - tail]);
        // …and in between, those still there in the same order
        let mut places: HashMap<u64, Vec<usize>> = HashMap::new();
        for (i, (hash, _)) in old.iter().enumerate().rev() {
            places.entry(*hash).or_default().push(i);
        }
        let mut same = vec![false; old.len()];
        let mut next = 0;
        let mut out: Area = [0; 4];
        for (hash, area) in new {
            let at = places.get_mut(hash).and_then(|v| {
                while v.last().is_some_and(|i| *i < next) {
                    v.pop();
                }
                v.pop()
            });
            match at {
                Some(i) => {
                    same[i] = true;
                    next = i + 1;
                }
                None => out = around(out, *area),
            }
        }
        for ((_, area), same) in old.iter().zip(same) {
            if !same {
                out = around(out, *area);
            }
        }
        (!is_empty(out)).then_some(out)
    }
}

/// A hash of a piece of the picture and the pixels it can touch.
fn fingerprint(p: &ClippedPrimitive, ppp: f32, w: usize, h: usize) -> (u64, Area) {
    let Primitive::Mesh(mesh) = &p.primitive else { return (0, [0; 4]) };
    let clip = clip_of(p, ppp, w, h);
    if is_empty(clip) {
        return (0, [0; 4]);
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut add = |v: u64| hash = (hash.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    add(match mesh.texture_id {
        TextureId::Managed(n) => n,
        TextureId::User(n) => !n,
    });
    add((clip[0] as u64) << 48 | (clip[1] as u64) << 32 | (clip[2] as u64) << 16 | clip[3] as u64);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for v in &mesh.vertices {
        add((v.pos.x.to_bits() as u64) << 32 | v.pos.y.to_bits() as u64);
        add((v.uv.x.to_bits() as u64) << 32 | v.uv.y.to_bits() as u64);
        add(u32::from_ne_bytes(v.color.to_array()) as u64);
        (x0, y0) = (x0.min(v.pos.x), y0.min(v.pos.y));
        (x1, y1) = (x1.max(v.pos.x), y1.max(v.pos.y));
    }
    for i in mesh.indices.chunks(2) {
        add((i[0] as u64) << 32 | i.get(1).copied().unwrap_or(0) as u64);
    }
    let lo = |v: f32| (v * ppp).floor().max(0.0) as usize;
    let hi = |v: f32| (v * ppp).ceil().max(0.0) as usize;
    (hash, both(clip, [lo(x0), lo(y0), hi(x1), hi(y1)]))
}

/// Some rows of the picture: what one thread draws at a time.
struct Strip<'a> {
    buf: &'a mut [u32],
    w: usize,
    /// The first row.
    top: usize,
}

/// Triangles are skipped in groups of this many when none of them is in a strip.
const GROUP: usize = 32;

/// One piece of the picture, ready to be drawn in strips.
struct Piece<'a> {
    mesh: &'a Mesh,
    tex: &'a Texture,
    clip: Area,
    /// First and last row of each group of triangles.
    rows: Vec<(f32, f32)>,
}

/// Draws the `area` of the picture: `bg`, then everything in `prims`.
pub fn paint(target: &mut Target, textures: &Textures, prims: &[ClippedPrimitive], ppp: f32, bg: u32, area: Area) {
    let area = both(area, [0, 0, target.w, target.h]);
    if is_empty(area) {
        return;
    }
    let pieces: Vec<Piece> = prims
        .iter()
        .filter_map(|p| {
            let Primitive::Mesh(mesh) = &p.primitive else { return None };
            let tex = textures.map.get(&mesh.texture_id)?;
            let clip = both(clip_of(p, ppp, target.w, target.h), area);
            if is_empty(clip) {
                return None;
            }
            let rows = mesh
                .indices
                .chunks(GROUP * 3)
                .map(|g| {
                    g.iter().filter_map(|i| mesh.vertices.get(*i as usize)).fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v.pos.y * ppp), hi.max(v.pos.y * ppp)))
                })
                .collect();
            Some(Piece { mesh, tex, clip, rows })
        })
        .collect();
    let draw = |s: &mut Strip| {
        let rows = s.buf.len() / s.w;
        for row in s.buf.chunks_exact_mut(s.w) {
            row[area[0]..area[2]].fill(bg);
        }
        for p in &pieces {
            let clip = both(p.clip, [0, s.top, s.w, s.top + rows]);
            if !is_empty(clip) {
                draw_mesh(s, p, ppp, clip);
            }
        }
    };
    let (w, height) = (target.w, area[3] - area[1]);
    let buf = &mut target.buf[area[1] * w..area[3] * w];
    // starting threads takes a moment, so small changes are drawn right here
    let threads = if (area[2] - area[0]) * height < 120_000 { 1 } else { cores() };
    if threads == 1 {
        draw(&mut Strip { buf, w, top: area[1] });
        return;
    }
    // more strips than threads, since some have far more in them than others
    let step = height.div_ceil(threads * 3).max(8);
    let strips = Mutex::new(buf.chunks_mut(step * w).enumerate());
    let work = || {
        loop {
            let next = strips.lock().unwrap().next();
            let Some((i, buf)) = next else { break };
            draw(&mut Strip { buf, w, top: area[1] + i * step });
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            s.spawn(work);
        }
        work();
    });
}

/// How many threads draw a big change.
fn cores() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8))
}

#[inline(always)]
fn mul(a: u8, b: u8) -> u8 {
    ((a as u32 * b as u32 + 127) / 255) as u8
}

#[inline(always)]
fn blend(dst: u32, s: [u8; 4]) -> u32 {
    let a = s[3] as u32;
    if a == 255 {
        return pack(s);
    }
    if a == 0 && s[0] == 0 && s[1] == 0 && s[2] == 0 {
        return dst;
    }
    let inv = 255 - a;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let r = (s[0] as u32 + (dr * inv + 127) / 255).min(255);
    let g = (s[1] as u32 + (dg * inv + 127) / 255).min(255);
    let b = (s[2] as u32 + (db * inv + 127) / 255).min(255);
    r << 16 | g << 8 | b
}

#[inline(always)]
fn pack(s: [u8; 4]) -> u32 {
    (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32
}

/// `blend` of one color over a row of pixels, several at a time.
fn blend_row(row: &mut [u32], s: [u8; 4]) {
    if s[3] == 255 {
        row.fill(pack(s));
        return;
    }
    if s[..3].iter().any(|c| *c > s[3]) {
        // brighter than its own opacity (additive): needs the clamping
        row.iter_mut().for_each(|d| *d = blend(*d, s));
        return;
    }
    let inv = (255 - s[3]) as u16;
    let add = [s[2], s[1], s[0], 0];
    // (v + 128 + (v + 128) / 256) / 256 is v / 255, rounded; in u16 so the compiler can do
    // eight at once
    let one = |d: u8, s: u8| {
        let v = d as u16 * inv + 128;
        ((v + (v >> 8)) >> 8) as u8 + s
    };
    let mut fours = row.chunks_exact_mut(4);
    for c in &mut fours {
        let mut b = [0u8; 16];
        for k in 0..4 {
            b[k * 4..k * 4 + 4].copy_from_slice(&c[k].to_le_bytes());
        }
        for (k, v) in b.iter_mut().enumerate() {
            *v = one(*v, add[k & 3]);
        }
        for k in 0..4 {
            c[k] = u32::from_le_bytes([b[k * 4], b[k * 4 + 1], b[k * 4 + 2], b[k * 4 + 3]]);
        }
    }
    fours.into_remainder().iter_mut().for_each(|d| *d = blend(*d, s));
}

impl Texture {
    #[inline(always)]
    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        let x = ((u * self.w as f32) as isize).clamp(0, self.w as isize - 1) as usize;
        let y = ((v * self.h as f32) as isize).clamp(0, self.h as isize - 1) as usize;
        self.px[y * self.w + x]
    }
}

#[inline(always)]
fn modulate(t: [u8; 4], c: [u8; 4]) -> [u8; 4] {
    [mul(t[0], c[0]), mul(t[1], c[1]), mul(t[2], c[2]), mul(t[3], c[3])]
}

#[derive(Clone, Copy)]
struct V {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    c: [f32; 4],
}

fn conv(v: &Vertex, ppp: f32) -> V {
    let c = v.color.to_array();
    V {
        x: v.pos.x * ppp,
        y: v.pos.y * ppp,
        u: v.uv.x,
        v: v.uv.y,
        c: [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32],
    }
}

/// Tie-breaking rule for pixels exactly on an edge: anti-symmetric, so a pixel on the edge
/// shared by two triangles is drawn by exactly one of them (no double-blended seams).
#[inline(always)]
fn owns_edge(a: &V, b: &V) -> bool {
    a.y > b.y || (a.y == b.y && a.x < b.x)
}

fn draw_mesh(t: &mut Strip, p: &Piece, ppp: f32, clip: Area) {
    let mesh = p.mesh;
    for (g, (lo, hi)) in mesh.indices.chunks(GROUP * 3).zip(&p.rows) {
        if *hi < clip[1] as f32 || *lo > clip[3] as f32 {
            continue;
        }
        let mut k = 0;
        while k + 3 <= g.len() {
            // a letter is two triangles with the same picture and color: draw it in one go
            if k + 6 <= g.len() && draw_glyph(t, p.tex, mesh, &g[k..k + 6], ppp, clip) {
                k += 6;
                continue;
            }
            draw_triangle::<false>(t, p.tex, mesh, &g[k..k + 3], ppp, clip);
            k += 3;
        }
    }
}

/// Draws an upright one-color textured rectangle made of two triangles whose texture isn't
/// stretched, which is how letters come. False: it isn't one, nothing was drawn.
fn draw_glyph(t: &mut Strip, tex: &Texture, mesh: &Mesh, i: &[u32], ppp: f32, clip: Area) -> bool {
    if i[3] != i[2] || i[4] != i[1] {
        return false;
    }
    let at = |k: usize| mesh.vertices.get(i[k] as usize);
    let (Some(a), Some(b), Some(c), Some(d)) = (at(0), at(1), at(2), at(5)) else { return false };
    if a.color != b.color || a.color != c.color || a.color != d.color || a.uv == d.uv {
        return false;
    }
    // a b
    // c d
    let square = |f: fn(&Vertex) -> egui::Pos2| {
        let (a, b, c, d) = (f(a), f(b), f(c), f(d));
        a.y == b.y && c.y == d.y && a.x == c.x && b.x == d.x && a.x < b.x && a.y < c.y
    };
    if !square(|v| v.pos) || !square(|v| v.uv) {
        return false;
    }
    let (l, top) = (a.pos.x * ppp, a.pos.y * ppp);
    let (w, h) = (d.pos.x * ppp - l, d.pos.y * ppp - top);
    let (u, v) = (a.uv.x * tex.w as f32, a.uv.y * tex.h as f32);
    let (tw, th) = (d.uv.x * tex.w as f32 - u, d.uv.y * tex.h as f32 - v);
    let whole = |x: f32| (x - x.round()).abs() < 0.01;
    if !(whole(l) && whole(top) && whole(w) && whole(h) && whole(u) && whole(v)) || (tw - w).abs() > 0.01 || (th - h).abs() > 0.01 {
        return false;
    }
    let (l, top, u, v) = (l.round() as isize, top.round() as isize, u.round() as isize, v.round() as isize);
    let (w, h) = (w.round() as isize, h.round() as isize);
    if u < 0 || v < 0 || u + w > tex.w as isize || v + h > tex.h as isize {
        return false;
    }
    let (x0, x1) = (l.max(clip[0] as isize), (l + w).min(clip[2] as isize));
    let (y0, y1) = (top.max(clip[1] as isize), (top + h).min(clip[3] as isize));
    if x0 >= x1 {
        return true;
    }
    let color = a.color.to_array();
    for y in y0..y1 {
        let row = (y as usize - t.top) * t.w;
        let dst = &mut t.buf[row + x0 as usize..row + x1 as usize];
        let from = (v + y - top) as usize * tex.w + (u + x0 - l) as usize;
        for (d, s) in dst.iter_mut().zip(&tex.px[from..]) {
            if *s != [0; 4] {
                *d = blend(*d, modulate(*s, color));
            }
        }
    }
    true
}

/// `PLAIN`: pixel by pixel, without the shortcuts (to compare with).
fn draw_triangle<const PLAIN: bool>(t: &mut Strip, tex: &Texture, mesh: &Mesh, tri: &[u32], ppp: f32, clip: Area) {
    let (Some(a), Some(b), Some(c)) = (
        mesh.vertices.get(tri[0] as usize),
        mesh.vertices.get(tri[1] as usize),
        mesh.vertices.get(tri[2] as usize),
    ) else {
        return;
    };
    let (ys, bottom) = ([a.pos.y * ppp, b.pos.y * ppp, c.pos.y * ppp], clip[3] as f32);
    if ys.iter().all(|y| *y < clip[1] as f32) || ys.iter().all(|y| *y > bottom) {
        return;
    }
    let solid = a.color == b.color && b.color == c.color && a.uv == b.uv && b.uv == c.uv;
    let (mut a, mut b, mut c) = (conv(a, ppp), conv(b, ppp), conv(c, ppp));
    let mut area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    if area.abs() < 1e-8 {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut b, &mut c);
        area = -area;
    }
    let minx = a.x.min(b.x).min(c.x).floor().max(clip[0] as f32) as usize;
    let maxx = (a.x.max(b.x).max(c.x).ceil() as usize).min(clip[2]);
    let miny = a.y.min(b.y).min(c.y).floor().max(clip[1] as f32) as usize;
    let maxy = (a.y.max(b.y).max(c.y).ceil() as usize).min(clip[3]);
    if minx >= maxx || miny >= maxy {
        return;
    }
    // Count from the triangle's corner instead of the window's: with big numbers the rounding
    // errors are enough to read letters from the wrong place in the font texture.
    let (ox, oy) = (a.x.min(b.x).min(c.x).floor(), a.y.min(b.y).min(c.y).floor());
    for v in [&mut a, &mut b, &mut c] {
        v.x -= ox;
        v.y -= oy;
    }

    // Edge functions e(p) = A*x + B*y + C, positive inside.
    // e0 is opposite a (edge b->c), e1 opposite b (c->a), e2 opposite c (a->b).
    let edge = |p: &V, q: &V| {
        let ea = p.y - q.y;
        let eb = q.x - p.x;
        let ec = p.x * q.y - p.y * q.x;
        (ea, eb, ec)
    };
    let e = [edge(&b, &c), edge(&c, &a), edge(&a, &b)];
    let own = [owns_edge(&b, &c), owns_edge(&c, &a), owns_edge(&a, &b)];
    let inv_area = 1.0 / area;

    let solid_px = if solid {
        let s = tex.sample(a.u, a.v);
        let col = [a.c[0] as u8, a.c[1] as u8, a.c[2] as u8, a.c[3] as u8];
        Some(modulate(s, col))
    } else {
        None
    };
    if solid_px == Some([0; 4]) {
        return;
    }
    // everywhere the same spot of the texture (all the soft edges): look it up once
    let one_texel = (!PLAIN && a.u == b.u && b.u == c.u && a.v == b.v && b.v == c.v).then(|| tex.sample(a.u, a.v));

    for y in miny..maxy {
        let py = y as f32 + 0.5 - oy;
        // Find the span [lo, hi) of x where all edge functions are >= 0.
        let mut lo = minx as f32 - ox;
        let mut hi = maxx as f32 - ox;
        let mut empty = false;
        for (ea, eb, ec) in e {
            let k = eb * py + ec; // e = ea*x + k
            if ea > 0.0 {
                lo = lo.max(-k / ea - 0.5 - 1.0);
            } else if ea < 0.0 {
                hi = hi.min(-k / ea - 0.5 + 2.0);
            } else if k < 0.0 {
                empty = true;
            }
        }
        if empty || lo >= hi {
            continue;
        }
        let x0 = ((lo + ox).floor().max(minx as f32)) as usize;
        let x1 = ((hi + ox).ceil() as usize).min(maxx);
        let row = (y - t.top) * t.w;
        let weights = |x: usize| {
            let px = x as f32 + 0.5 - ox;
            (
                e[0].0 * px + e[0].1 * py + e[0].2,
                e[1].0 * px + e[1].1 * py + e[1].2,
                e[2].0 * px + e[2].1 * py + e[2].2,
            )
        };
        let inside = |x: usize| {
            let (w0, w1, w2) = weights(x);
            !(w0 < 0.0 || w1 < 0.0 || w2 < 0.0)
                && !((w0 == 0.0 && !own[0]) || (w1 == 0.0 && !own[1]) || (w2 == 0.0 && !own[2]))
        };
        // Triangles are convex: find the exact span ends, then fill without per-pixel tests.
        let Some(first) = (x0..x1).find(|&x| inside(x)) else { continue };
        let last = (first..x1).rev().find(|&x| inside(x)).unwrap_or(first);
        if let Some(s) = solid_px {
            let span = &mut t.buf[row + first..=row + last];
            if PLAIN {
                span.iter_mut().for_each(|d| *d = blend(*d, s));
            } else {
                blend_row(span, s);
            }
            continue;
        }
        for x in first..=last {
            let (w0, w1, _) = weights(x);
            let (l0, l1) = (w0 * inv_area, w1 * inv_area);
            let l2 = 1.0 - l0 - l1;
            let col = [
                (a.c[0] * l0 + b.c[0] * l1 + c.c[0] * l2 + 0.5) as u8,
                (a.c[1] * l0 + b.c[1] * l1 + c.c[1] * l2 + 0.5) as u8,
                (a.c[2] * l0 + b.c[2] * l1 + c.c[2] * l2 + 0.5) as u8,
                (a.c[3] * l0 + b.c[3] * l1 + c.c[3] * l2 + 0.5) as u8,
            ];
            let texel = match one_texel {
                Some(t) => t,
                None => tex.sample(a.u * l0 + b.u * l1 + c.u * l2, a.v * l0 + b.v * l1 + c.v * l2),
            };
            let d = &mut t.buf[row + x];
            *d = blend(*d, modulate(texel, col));
        }
    }
}

/// How all of it was drawn before 0.2.7: one thread, everything, no shortcuts. The quick version
/// has to draw exactly the same.
#[cfg(test)]
pub fn paint_plain(target: &mut Target, textures: &Textures, prims: &[ClippedPrimitive], ppp: f32, bg: u32) {
    target.buf.fill(bg);
    for p in prims {
        let Primitive::Mesh(mesh) = &p.primitive else { continue };
        let Some(tex) = textures.map.get(&mesh.texture_id) else { continue };
        let clip = clip_of(p, ppp, target.w, target.h);
        if !is_empty(clip) {
            let mut all = Strip { buf: &mut *target.buf, w: target.w, top: 0 };
            mesh.indices.chunks_exact(3).for_each(|tri| draw_triangle::<true>(&mut all, tex, mesh, tri, ppp, clip));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ClippedShape, Shape, TessellationOptions, Tessellator};
    use egui::{Color32, Pos2, Rect, pos2, vec2};

    fn white() -> Textures {
        let mut tex = Textures::default();
        // 1x1 white texture standing in for the font atlas
        let img = egui::ColorImage::new([1, 1], vec![Color32::WHITE]);
        tex.set(TextureId::Managed(0), &ImageDelta::full(img, Default::default()));
        tex
    }

    fn prims(shapes: Vec<Shape>, size: f32) -> Vec<ClippedPrimitive> {
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(size, size));
        let mut t = Tessellator::new(1.0, TessellationOptions::default(), [1, 1], vec![]);
        // a clip rectangle each, so they stay separate pieces
        t.tessellate_shapes(shapes.into_iter().enumerate().map(|(k, shape)| ClippedShape { clip_rect: clip.expand(k as f32), shape, transform_after_tessellation: Default::default() }).collect())
    }

    fn render(center: Pos2) -> Vec<u32> {
        let p = prims(vec![Shape::circle_filled(center, 4.0, Color32::from_rgb(0, 150, 230))], 20.0);
        let mut buf = vec![0u32; 400];
        let mut target = Target { buf: &mut buf, w: 20, h: 20 };
        paint(&mut target, &white(), &p, 1.0, 0, [0, 0, 20, 20]);
        buf
    }

    #[test]
    fn small_circles_are_round() {
        for k in 0..10 {
            let c = pos2(10.0 + k as f32 * 0.1, 10.0 + k as f32 * 0.13);
            let buf = render(c);
            let corner = buf[(c.y as usize - 4) * 20 + (c.x as usize - 4)];
            let s: String = (0..20).map(|y| (0..20).map(|x| if buf[y*20+x] & 0xff > 200 { '#' } else if buf[y*20+x] != 0 { '+' } else { '.' }).collect::<String>() + "\n").collect();
            assert!(corner & 0xff < 120, "corner filled at {c:?}\n{s}");
        }
    }

    #[test]
    fn rows_blend_like_single_pixels() {
        let row: Vec<u32> = (0..1031u32).map(|i| i.wrapping_mul(0x01_35_79) & 0xff_ffff).collect();
        for s in [[0, 0, 0, 100], [30, 60, 90, 120], [255, 255, 255, 255], [1, 2, 3, 3], [90, 0, 0, 10], [0, 0, 0, 0]] {
            let want: Vec<u32> = row.iter().map(|d| blend(*d, s)).collect();
            let mut got = row.clone();
            blend_row(&mut got, s);
            assert!(got == want, "{s:?}");
        }
    }

    #[test]
    fn only_changes_are_drawn_again() {
        let dot = |x: f32, c: Color32| Shape::rect_filled(Rect::from_min_size(pos2(x, 10.0), vec2(6.0, 6.0)), 0.0, c);
        let (red, blue) = (Color32::RED, Color32::BLUE);
        let base = vec![dot(10.0, red), dot(30.0, red), dot(50.0, red), dot(70.0, red)];
        let mut c = Canvas::default();
        let mut go = |s: &[Shape], all: bool| c.changed(&prims(s.to_vec(), 100.0), 1.0, 100, 100, all);
        assert_eq!(go(&base, false), Some([0, 0, 100, 100]), "the first picture");
        assert_eq!(go(&base, false), None, "nothing changed");
        assert_eq!(go(&base, true), Some([0, 0, 100, 100]), "the picture was lost");
        // one changes color: just its place (plus the soft edge)
        let mut s = base.clone();
        s[1] = dot(30.0, blue);
        let near = |a: Option<Area>, l: usize, r: usize| a.is_some_and(|a| a[0].abs_diff(l) <= 1 && a[2].abs_diff(r) <= 1 && a[1].abs_diff(10) <= 1 && a[3].abs_diff(16) <= 1);
        let a = go(&s, false);
        assert!(near(a, 30, 36), "{a:?}");
        // one moves: both its old and its new place
        s[1] = dot(35.0, blue);
        let a = go(&s, false);
        assert!(near(a, 30, 41), "{a:?}");
    }
}
