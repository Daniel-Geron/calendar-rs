//! Embeds the app icon in gcal.exe (shown by Explorer, the taskbar and shortcuts).
//! The icon is drawn by `src/icon.rs`, packed into a Windows `.res` file here and passed to the
//! linker, so no image files, `rc.exe` or extra crates are needed.

#[allow(dead_code)]
#[path = "src/icon.rs"]
mod icon;

fn entry(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    let w32 = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
    let w16 = |o: &mut Vec<u8>, v: u16| o.extend_from_slice(&v.to_le_bytes());
    w32(out, data.len() as u32); // DataSize
    w32(out, 32); // HeaderSize
    w16(out, 0xffff);
    w16(out, kind); // TYPE
    w16(out, 0xffff);
    w16(out, id); // NAME
    w32(out, 0); // DataVersion
    w16(out, flags); // MemoryFlags
    w16(out, 0x0409); // LanguageId
    w32(out, 0); // Version
    w32(out, 0); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// The icon drawn 4× larger and averaged down, for smooth edges.
fn smooth(size: usize) -> Vec<u8> {
    let k = 4;
    let (big, _, _) = icon::rgba(size * k);
    let mut out = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0u32; 4];
            for dy in 0..k {
                for dx in 0..k {
                    let i = ((y * k + dy) * size * k + x * k + dx) * 4;
                    let a = big[i + 3] as u32;
                    for c in 0..3 {
                        acc[c] += big[i + c] as u32 * a;
                    }
                    acc[3] += a;
                }
            }
            let o = (y * size + x) * 4;
            if acc[3] > 0 {
                for c in 0..3 {
                    out[o + c] = (acc[c] / acc[3]) as u8;
                }
                out[o + 3] = (acc[3] / (k * k) as u32) as u8;
            }
        }
    }
    out
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    let mut res = vec![];
    entry(&mut res, 0, 0, 0, &[]); // the empty first entry every .res file starts with
    let mut group = vec![0u8, 0, 1, 0];
    let sizes = [16usize, 20, 24, 32, 40, 48, 64, 128, 256];
    group.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    for (i, &size) in sizes.iter().enumerate() {
        let png = icon::png(&smooth(size), size as u32, size as u32);
        let id = i as u16 + 1;
        entry(&mut res, RT_ICON, id, 0x1010, &png);
        let dim = if size >= 256 { 0 } else { size as u8 };
        group.extend_from_slice(&[dim, dim, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planes
        group.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        group.extend_from_slice(&(png.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
