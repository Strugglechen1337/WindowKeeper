//! Procedurally generated tray icon (no external asset needed).

/// Icon edge length in pixels.
pub const SIZE: u32 = 32;

/// Color of the icon at a point (0..32 in both directions), `None` outside.
fn color_at(x: f32, y: f32) -> Option<[f32; 3]> {
    const RADIUS: f32 = 6.5;
    let n = SIZE as f32;
    let corner = |v: f32| (RADIUS - v).max(v - (n - RADIUS)).max(0.0);
    if corner(x).hypot(corner(y)) > RADIUS {
        return None;
    }
    Some(if (6.0..26.0).contains(&x) && (8.0..26.0).contains(&y) {
        if y < 12.0 {
            [38.0, 99.0, 190.0] // title bar
        } else {
            [245.0, 248.0, 252.0] // window body
        }
    } else {
        [52.0, 120.0, 220.0] // background
    })
}

/// RGBA pixels (tray and window icon) of a blue rounded square showing a
/// stylised window.
pub fn rgba() -> Vec<u8> {
    render(SIZE)
}

/// The icon with `size` pixels edge length and smooth edges.
pub fn render(size: u32) -> Vec<u8> {
    const SUB: u32 = 4; // samples per pixel and direction
    let scale = SIZE as f32 / (size * SUB) as f32;
    let mut px = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut sum, mut hits) = ([0.0; 3], 0.0);
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let at = |p: u32, s: u32| ((p * SUB + s) as f32 + 0.5) * scale;
                    if let Some(c) = color_at(at(x, sx), at(y, sy)) {
                        hits += 1.0;
                        for (total, part) in sum.iter_mut().zip(c) {
                            *total += part;
                        }
                    }
                }
            }
            px.extend(sum.map(|c| (c / f32::max(hits, 1.0)).round() as u8));
            px.push((hits * 255.0 / (SUB * SUB) as f32).round() as u8);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_expected_size_and_visible_pixels() {
        let p = rgba();
        assert_eq!(p.len(), (SIZE * SIZE * 4) as usize);
        assert!(p.chunks(4).filter(|c| c[3] == 255).count() > 500);
        // Transparent corner.
        assert_eq!(p[3], 0);
        assert_eq!(render(128).len(), 128 * 128 * 4);
    }
}
