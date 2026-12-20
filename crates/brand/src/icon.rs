//! The app mark (`web/assets/polter-icon.svg`) drawn into small pixel buffers, for tray icons
//! that take pixels rather than a file: the dark tile, the ghost with its eye, the ringed
//! screen and the pointer. The corona glow is left out and the ring is drawn thicker, so the
//! mark still reads at 16 pixels; the pointer is drawn larger for the same reason.

/// Side of the square the mark is drawn in, as in the SVG.
const VIEW: f64 = 1024.0;
/// Samples per pixel along each axis.
const SUPERSAMPLE: u32 = 4;

const TILE: [u8; 3] = [0x08, 0x08, 0x0d];
const GHOST: [u8; 3] = [0xf7, 0xf3, 0xec];
const AMBER: [u8; 3] = [0xf4, 0xb8, 0x60];
const RING: [u8; 3] = [0xf9, 0xd9, 0xa6];
const BADGE: [u8; 3] = [0xe5, 0x48, 0x4d];

/// The mark as `size` x `size` pixels, 4 bytes each in ARGB order (big-endian ARGB32, as
/// StatusNotifierItem's `IconPixmap` wants), rows from the top. With `badge`, a red dot in
/// the lower right corner says the computer is being viewed.
pub fn mark_argb(size: u32, badge: bool) -> Vec<u8> {
    let ghost = ghost_outline();
    let pointer = [
        (420.0, 410.0),
        (420.0, 510.0),
        (444.0, 486.0),
        (463.0, 527.0),
        (481.0, 518.0),
        (462.0, 478.0),
        (496.0, 476.0),
    ];
    let paint = |x: f64, y: f64| -> Option<[u8; 3]> {
        if badge && within_circle(x, y, 820.0, 820.0, 204.0) {
            let inner = within_circle(x, y, 820.0, 820.0, 160.0);
            return Some(if inner { BADGE } else { TILE });
        }
        // The pointer is drawn larger than in the SVG, about its middle, to stay visible.
        let (px, py) = (458.0 + (x - 458.0) / 1.8, 468.0 + (y - 468.0) / 1.8);
        if within_polygon(px, py, &pointer) {
            return Some(AMBER);
        }
        if within_circle(x, y, 450.0, 470.0, 234.0) {
            return Some(if within_circle(x, y, 450.0, 470.0, 196.0) {
                TILE
            } else {
                RING
            });
        }
        // The ghost is drawn turned 12 degrees about (630, 600): turn the point back.
        let (gx, gy) = rotate(x, y, 630.0, 600.0, -12f64.to_radians());
        if within_circle(gx, gy, 692.0, 552.0, 8.0) {
            return Some(TILE);
        }
        if within_ellipse(gx, gy, 692.0, 552.0, 26.0, 17.0) {
            return Some(AMBER);
        }
        if within_polygon(gx, gy, &ghost) {
            return Some(GHOST);
        }
        within_rounded_square(x, y, 300.0).then_some(TILE)
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let step = VIEW / f64::from(size * SUPERSAMPLE);
    let samples = f64::from(SUPERSAMPLE * SUPERSAMPLE);
    for py in 0..size {
        for px in 0..size {
            let (mut covered, mut sum) = (0u32, [0f64; 3]);
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let x = (f64::from(px * SUPERSAMPLE + sx) + 0.5) * step;
                    let y = (f64::from(py * SUPERSAMPLE + sy) + 0.5) * step;
                    if let Some(rgb) = paint(x, y) {
                        covered += 1;
                        for (s, c) in sum.iter_mut().zip(rgb) {
                            *s += f64::from(c);
                        }
                    }
                }
            }
            if covered == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let n = f64::from(covered);
            out.push((f64::from(covered) / samples * 255.0).round() as u8);
            out.extend(sum.iter().map(|s| (s / n).round() as u8));
        }
    }
    out
}

fn rotate(x: f64, y: f64, cx: f64, cy: f64, angle: f64) -> (f64, f64) {
    let (sin, cos) = angle.sin_cos();
    let (dx, dy) = (x - cx, y - cy);
    (cx + dx * cos - dy * sin, cy + dx * sin + dy * cos)
}

fn within_circle(x: f64, y: f64, cx: f64, cy: f64, r: f64) -> bool {
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn within_ellipse(x: f64, y: f64, cx: f64, cy: f64, rx: f64, ry: f64) -> bool {
    ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) <= 1.0
}

/// Inside the 1024 square with corners of radius `r`.
fn within_rounded_square(x: f64, y: f64, r: f64) -> bool {
    if !(0.0..=VIEW).contains(&x) || !(0.0..=VIEW).contains(&y) {
        return false;
    }
    let cx = x.clamp(r, VIEW - r);
    let cy = y.clamp(r, VIEW - r);
    within_circle(x, y, cx, cy, r)
}

/// Even-odd point in polygon.
fn within_polygon(x: f64, y: f64, points: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let (xi, yi) = points[i];
        let (xj, yj) = points[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// The ghost's body as a polygon: a half circle on top and a wavy hem of three quadratic
/// curves (`M525 540 A105 105 0 0 1 735 540 L735 690 Q700 664 665 690 Q630 716 595 690 Q560
/// 664 525 690 Z`).
fn ghost_outline() -> Vec<(f64, f64)> {
    let mut points = Vec::new();
    for i in 0..=24 {
        let a = std::f64::consts::PI * (1.0 + f64::from(i) / 24.0);
        points.push((630.0 + 105.0 * a.cos(), 540.0 + 105.0 * a.sin()));
    }
    points.push((735.0, 690.0));
    let hem = [
        ((700.0, 664.0), (665.0, 690.0)),
        ((630.0, 716.0), (595.0, 690.0)),
        ((560.0, 664.0), (525.0, 690.0)),
    ];
    let mut from = (735.0, 690.0);
    for (control, to) in hem {
        for i in 1..=8 {
            let t = f64::from(i) / 8.0;
            let u = 1.0 - t;
            points.push((
                u * u * from.0 + 2.0 * u * t * control.0 + t * t * to.0,
                u * u * from.1 + 2.0 * u * t * control.1 + t * t * to.1,
            ));
        }
        from = to;
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(icon: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * size + x) * 4) as usize;
        icon[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn mark_has_a_transparent_outside_and_the_brand_colours() {
        for size in [16, 22, 32, 48] {
            let icon = mark_argb(size, false);
            assert_eq!(icon.len(), (size * size * 4) as usize);
            // Rounded corners are clear, the middle of the tile is opaque.
            assert_eq!(pixel(&icon, size, 0, 0)[0], 0);
            assert_eq!(pixel(&icon, size, size / 2, size - 2)[0], 255);
        }
        let icon = mark_argb(64, false);
        // The pointer's amber, inside the ring.
        assert_eq!(pixel(&icon, 64, 27, 29), [255, 0xf4, 0xb8, 0x60]);
        // The ring itself: left edge of the circle, at its centre height.
        let ring = pixel(&icon, 64, 14, 29);
        assert_eq!(ring[0], 255);
        assert!(ring[1] > 0xe0 && ring[2] > 0xc0, "{ring:?}");
        // The ghost's body, to the right of the ring.
        assert_eq!(pixel(&icon, 64, 43, 41), [255, 0xf7, 0xf3, 0xec]);
    }

    #[test]
    fn badge_marks_the_lower_right_corner_only() {
        let plain = mark_argb(32, false);
        let badged = mark_argb(32, true);
        assert_eq!(pixel(&badged, 32, 25, 25), [255, 0xe5, 0x48, 0x4d]);
        assert_ne!(pixel(&plain, 32, 25, 25), pixel(&badged, 32, 25, 25));
        assert_eq!(pixel(&plain, 32, 8, 8), pixel(&badged, 32, 8, 8));
    }
}
