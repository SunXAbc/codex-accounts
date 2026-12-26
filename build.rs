use std::{env, fs, path::PathBuf, process::Command};
fn glyph(x: f64, y: f64) -> [u8; 4] {
    let dot = |cx: f64, cy: f64, r: f64| (x - cx).powi(2) + (y - cy).powi(2) <= r * r;
    let person = |cx: f64, cy: f64, k: f64, extra: f64| {
        let a = (x - cx) / k;
        let b = (y - cy) / k;
        dot(cx, cy, (14. + extra) * k)
            || ((a / (25. + extra)).powi(2) + ((b - 43.) / (23. + extra)).powi(2) <= 1.
                && b < 43. + extra
                && (a.abs() - 20.).max(0.).powi(2) + (b - 38.).max(0.).powi(2)
                    <= (5. + extra).powi(2))
    };
    if person(37., 40., 1., 0.) {
        return [250, 250, 254, 255];
    }
    if !person(37., 40., 1., 4.) && person(69., 33., 0.85, 0.) {
        return [173, 178, 201, 255];
    }
    if ((x - 50.).abs() - 27.).max(0.).powi(2) + ((y - 50.).abs() - 27.).max(0.).powi(2)
        <= 22. * 22.
    {
        [44, 45, 55, 255]
    } else {
        [0; 4]
    }
}
fn render(n: usize) -> Vec<u8> {
    let mut pixels = vec![];
    for y in 0..n {
        for x in 0..n {
            let mut sums = [0u32; 4];
            for i in 0..64 {
                let px = glyph(
                    ((x * 8 + i % 8) as f64 + 0.5) * 12.5 / n as f64,
                    ((y * 8 + i / 8) as f64 + 0.5) * 12.5 / n as f64,
                );
                for c in 0..4 {
                    sums[c] += px[c] as u32
                }
            }
            for c in 0..3 {
                pixels.push((sums[c] * 255 / sums[3].max(1)) as u8)
            }
            pixels.push((sums[3] / 64) as u8);
        }
    }
    pixels
}
fn entry(res: &mut Vec<u8>, t: u16, id: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for v in [65535, t, 65535, id, 0, 0, 0x1030, 0, 0, 0, 0, 0] {
        res.extend(v.to_le_bytes())
    }
    res.extend(data);
    while res.len() % 4 != 0 {
        res.push(0)
    }
}
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut res = vec![];
    entry(&mut res, 0, 0, &[]);
    res[20] = 0;
    res[21] = 0;
    let sizes = [16usize, 20, 24, 32, 40, 48, 64, 128, 256];
    let mut group = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    for (i, n) in sizes.into_iter().enumerate() {
        let pixels = render(n);
        if n == 64 {
            fs::write(out.join("users.rgba"), &pixels).unwrap()
        }
        let mut bmp = vec![];
        for v in [
            40u32,
            n as u32,
            (2 * n) as u32,
            0x200001,
            0,
            (n * n * 4) as u32,
            0,
            0,
            0,
            0,
        ] {
            bmp.extend(v.to_le_bytes())
        }
        for row in pixels.chunks_exact(n * 4).rev() {
            for px in row.chunks_exact(4) {
                bmp.extend([px[2], px[1], px[0], px[3]])
            }
        }
        bmp.resize(bmp.len() + n * n.div_ceil(32) * 4, 0);
        let id = i as u16 + 1;
        entry(&mut res, 3, id, &bmp);
        group.extend([n as u8, n as u8, 0, 0, 1, 0, 32, 0]);
        group.extend((bmp.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    let path = out.join("desk.res");
    fs::write(&path, res).unwrap();
    let obj = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "gnu" {
        let o = out.join("desk.o");
        assert!(
            Command::new("windres")
                .args(["-J", "res", "-O", "coff", "-i"])
                .arg(&path)
                .arg("-o")
                .arg(&o)
                .status()
                .unwrap()
                .success()
        );
        o
    } else {
        path
    };
    println!("cargo:rustc-link-arg={}", obj.display());
}
