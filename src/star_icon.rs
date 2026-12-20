//! The app icon: the orange 8-point star of `assets/icon.svg`, rasterized
//! without external assets. Shared by the window icon (runtime) and `build.rs`
//! (the `.ico` embedded in the Windows executable).

/// Brand orange of the star.
pub const STAR_RGB: [u8; 3] = [0xD9, 0x77, 0x57];

/// RGBA pixels (`n`×`n`, row-major) of the star, anti-aliased with 4×4
/// supersampling.
pub fn rasterize(n: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let scale = n as f32 / 64.0;
    let (outer, inner, c) = (30.0 * scale, 8.5 * scale, 32.0 * scale);
    let poly: Vec<(f32, f32)> = (0..16)
        .map(|i| {
            let a = std::f32::consts::TAU * i as f32 / 16.0 - std::f32::consts::FRAC_PI_2;
            let r = if i % 2 == 0 { outer } else { inner };
            (c + r * a.cos(), c + r * a.sin())
        })
        .collect();
    let inside = |x: f32, y: f32| {
        let mut hit = false;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                hit = !hit;
            }
            j = i;
        }
        hit
    };
    let mut rgba = Vec::with_capacity((n * n * 4) as usize);
    for py in 0..n {
        for px in 0..n {
            let mut cnt = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    if inside(x, y) {
                        cnt += 1;
                    }
                }
            }
            let a = (cnt * 255 / (SS * SS)) as u8;
            rgba.extend_from_slice(&[STAR_RGB[0], STAR_RGB[1], STAR_RGB[2], a]);
        }
    }
    rgba
}
