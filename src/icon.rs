//! The app icon, drawn in code (no image files or decoders needed).

/// RGBA pixels of a `size`×`size` calendar icon in the Windows 11 (Fluent) style:
/// a soft-shadowed rounded page with a gradient blue header and a date grid with
/// today highlighted. Shapes are signed distance fields, so every size is anti-aliased.
pub fn rgba(size: usize) -> (Vec<u8>, u32, u32) {
    draw(size, true)
}

/// The same page without the date grid, for the logo in the app (which shows today's date).
pub fn page(size: usize) -> Vec<u8> {
    draw(size, false).0
}

fn draw(size: usize, dates: bool) -> (Vec<u8>, u32, u32) {
    let k = 64.0 / size as f32; // design units per pixel (the design is 64×64)
    let mut px = vec![0u8; size * size * 4];
    let (l, t, r, b, rad) = (6.0, 7.0, 58.0, 57.0, 9.0);
    let small = size <= 24;
    let (grid, gx0, gy0, step, cell, hot) = if small {
        ((3, 2), 13.0, 27.0, (14.0, 13.0), (10.0, 9.0), (0, 1))
    } else {
        ((4, 3), 13.5, 27.0, (10.0, 9.0), (7.0, 6.0), (1, 2))
    };
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            let mut c = [0.0f32; 4]; // premultiplied RGBA

            // soft drop shadow under the page
            let ds = rrect(fx, fy - 1.5, l, t, r, b, rad);
            over(&mut c, [0.05, 0.1, 0.2], 0.28 * (1.0 - smooth(-2.0, 3.5, ds)));

            let d = rrect(fx, fy, l, t, r, b, rad);
            let page = cov(d, k);
            if page > 0.0 {
                // body: white fading to a cool light grey
                let v = ((fy - t) / (b - t)).clamp(0.0, 1.0);
                over(&mut c, mix(hex(0xffffff), hex(0xe9eef5), v), page);
                // header band: diagonal blue gradient
                let hb = 21.0;
                let head = page * cov(fy - hb, k);
                let g = (((fx - l) / (r - l)) * 0.45 + ((fy - t) / (hb - t)) * 0.55).clamp(0.0, 1.0);
                over(&mut c, mix(hex(0x4aa8f8), hex(0x0f62c2), g), head);
                // faint light line where the header meets the body
                over(&mut c, hex(0x0a3f8a), 0.18 * page * cov(fy - hb - 0.9, k) * (1.0 - cov(fy - hb, k)));
                // thin edge so the page reads on white backgrounds
                over(&mut c, hex(0x2a3b55), 0.16 * page * (1.0 - cov(d + 1.1, k)));
                // binder tabs
                for tx in [21.0, 43.0] {
                    let tab = cov(rrect(fx, fy, tx - 2.2, 3.5, tx + 2.2, 13.0, 2.2), k);
                    over(&mut c, hex(0xffffff), 0.9 * tab);
                }
            }
            // tabs stick out above the page too
            for tx in [21.0, 43.0] {
                let tab = cov(rrect(fx, fy, tx - 2.2, 3.5, tx + 2.2, 13.0, 2.2), k);
                if page < 1.0 {
                    over(&mut c, hex(0x0b4fa3), tab * (1.0 - page));
                }
            }

            // date grid with today highlighted: 4×3 cells, or 3×2 bigger ones at small sizes
            // where the fine grid would blur into grey
            for row in 0..if dates { grid.1 } else { 0 } {
                for col in 0..grid.0 {
                    let (cx, cy) = (gx0 + col as f32 * step.0, gy0 + row as f32 * step.1);
                    let a = cov(rrect(fx, fy, cx, cy, cx + cell.0, cy + cell.1, cell.0 / 4.0), k);
                    if a > 0.0 {
                        let today = (row, col) == hot;
                        let col_ = if today { mix(hex(0x3a95f0), hex(0x0f62c2), ((fy - cy) / cell.1).clamp(0.0, 1.0)) } else { hex(0xc3cedc) };
                        over(&mut c, col_, a);
                    }
                }
            }

            let i = (y * size + x) * 4;
            if c[3] > 0.0 {
                for ch in 0..3 {
                    px[i + ch] = ((c[ch] / c[3]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
                px[i + 3] = (c[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
    (px, size as u32, size as u32)
}

/// Signed distance from (x, y) to a rounded rectangle (negative inside).
fn rrect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> f32 {
    let (cx, cy) = ((l + r) / 2.0, (t + b) / 2.0);
    let qx = (x - cx).abs() - ((r - l) / 2.0 - rad);
    let qy = (y - cy).abs() - ((b - t) / 2.0 - rad);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad
}

/// Pixel coverage of the inside (d < 0) of a distance field.
fn cov(d: f32, k: f32) -> f32 {
    (0.5 - d / k).clamp(0.0, 1.0)
}

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hex(v: u32) -> [f32; 3] {
    [((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0]
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Paints `rgb` at opacity `a` over the premultiplied colour `c`.
fn over(c: &mut [f32; 4], rgb: [f32; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    for ch in 0..3 {
        c[ch] = rgb[ch] * a + c[ch] * (1.0 - a);
    }
    c[3] = a + c[3] * (1.0 - a);
}

// ------------------------------------------------------------------ tiny PNG encoder

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// Uncompressed ("stored" deflate) RGBA PNG.
pub fn png(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * 4 + 1) as usize * h as usize);
    for row in rgba.chunks_exact(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push((i + 1 == chunks.len()) as u8);
        let n = c.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    /// `ICON_PREVIEW=dir cargo test icon_preview -- --ignored` writes the icon at several sizes.
    #[test]
    #[ignore]
    fn icon_preview() {
        let dir = std::env::var("ICON_PREVIEW").unwrap();
        for n in [16, 24, 32, 48, 64, 256] {
            let (px, w, h) = super::rgba(n);
            std::fs::write(format!("{dir}/icon{n}.png"), super::png(&px, w, h)).unwrap();
        }
    }

    #[test]
    fn crc() {
        assert_eq!(super::crc32(b"IEND"), 0xae42_6082);
    }
}
