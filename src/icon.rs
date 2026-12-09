//! The app icon, drawn in code (no image files or decoders needed).

/// RGBA pixels of a `size`×`size` calendar icon.
pub fn rgba(size: usize) -> (Vec<u8>, u32, u32) {
    let k = 64.0 / size as f32; // work in 64-unit design coordinates
    let mut px = vec![0u8; size * size * 4];
    let blue = [0x1a, 0x73, 0xe8];
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            let (l, t, r, b, rad) = (4.0, 6.0, 60.0, 60.0, 10.0f32);
            let cx = fx.clamp(l + rad, r - rad);
            let cy = fy.clamp(t + rad, b - rad);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            if !(fx >= l && fx <= r && fy >= t && fy <= b && d <= rad) {
                continue;
            }
            let i = (y * size + x) * 4;
            let header = fy < 22.0;
            let border = fx < l + 4.0 || fx > r - 4.0 || fy > b - 4.0;
            let cell = !header && !border && {
                let gx = ((fx - 12.0) / 10.0).fract();
                let gy = ((fy - 28.0) / 9.0).fract();
                fx > 12.0 && fx < 54.0 && fy > 28.0 && fy < 55.0 && gx < 0.55 && gy < 0.55
            };
            let c = if header || border { blue } else if cell { [0x8a, 0xb4, 0xf8] } else { [0xff, 0xff, 0xff] };
            px[i..i + 3].copy_from_slice(&c);
            px[i + 3] = 255;
        }
    }
    // binder rings
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = ((x as f32 + 0.5) * k, (y as f32 + 0.5) * k);
            if (4.0..12.0).contains(&fy) && ((18.0..22.0).contains(&fx) || (42.0..46.0).contains(&fx)) {
                let i = (y * size + x) * 4;
                px[i..i + 4].copy_from_slice(&[0x17, 0x4e, 0xa6, 255]);
            }
        }
    }
    (px, size as u32, size as u32)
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
    #[test]
    fn crc() {
        assert_eq!(super::crc32(b"IEND"), 0xae42_6082);
    }
}
