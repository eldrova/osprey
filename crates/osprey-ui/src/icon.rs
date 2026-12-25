//! The tray glyph as pixels. Windows asks for the icon at the taskbar's scale, and the app ships
//! no image files, so the glyph is drawn from the sketch's path at whatever size is asked.

/// The glyph's strokes in the sketch's 20-unit viewBox: two arrows, one each way. The path is
/// `M3 7h12M12 4l3 3-3 3M17 13H5M8 10l-3 3 3 3` from `docs/ui-sketch.html`. The bottom arrow is
/// the top one turned half a turn about the centre.
const TOP_ARROW: [&[(f32, f32)]; 2] = [
    &[(3.0, 7.0), (15.0, 7.0)],
    &[(12.0, 4.0), (15.0, 7.0), (12.0, 10.0)],
];
const BOTTOM_ARROW: [&[(f32, f32)]; 2] = [
    &[(17.0, 13.0), (5.0, 13.0)],
    &[(8.0, 10.0), (5.0, 13.0), (8.0, 16.0)],
];
/// The top arrow's shaft.
const TOP_SHAFT_Y: f32 = 7.0;
const VIEW_BOX: f32 = 20.0;
/// The sketch's `stroke-width`, with round caps and joins.
const STROKE_WIDTH: f32 = 1.6;
/// Samples per pixel along each axis, for smooth edges.
const SAMPLES: u32 = 4;

/// The glyph's coverage at `size` by `size` pixels, 0 to 255, row by row from the top.
///
/// The strokes are fitted to the pixel grid, as icon designers do by hand: the width becomes a
/// whole number of pixels, and each shaft moves less than a pixel so its edges fall between
/// rows. Otherwise a shaft at 125% scale spreads over two grey rows.
pub fn coverage(size: u32) -> Vec<u8> {
    let size_usize = size as usize;
    let mut out = vec![0u8; size_usize * size_usize];
    if size == 0 {
        return out;
    }
    let unit = VIEW_BOX / size as f32;
    let pixels = (STROKE_WIDTH / unit).round().max(1.0);
    let reach = pixels * unit / 2.0;
    let shaft = TOP_SHAFT_Y / unit;
    let fitted = if pixels as u32 % 2 == 1 {
        shaft.floor() + 0.5
    } else {
        shaft.round()
    };
    // The bottom arrow moves the other way, so the glyph keeps its half-turn symmetry.
    let shift = (fitted - shaft) * unit;
    let total = SAMPLES * SAMPLES;
    for y in 0..size {
        for x in 0..size {
            let mut hits = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * unit;
                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * unit;
                    if inside(px, py, reach, shift) {
                        hits += 1;
                    }
                }
            }
            out[y as usize * size_usize + x as usize] = ((hits * 255 + total / 2) / total) as u8;
        }
    }
    out
}

/// The glyph in `rgb` as 32-bit pixels in Windows order, blue, green, red and alpha, with
/// straight alpha, row by row from the top. This is what `CreateIconIndirect` takes from a
/// top-down DIB section.
pub fn bgra(size: u32, rgb: [u8; 3]) -> Vec<u8> {
    let [red, green, blue] = rgb;
    coverage(size)
        .into_iter()
        .flat_map(|alpha| [blue, green, red, alpha])
        .collect()
}

/// The busy icon's glyph scale, the sketch's `.tray[data-busy=true] svg{transform:scale(.72)}`.
const BUSY_SCALE: f32 = 0.72;

/// How many steps the ring's progress takes. The tray icon is redrawn only when the step
/// changes, so a transfer changes it at most this many times.
pub const RING_STEPS: u32 = 48;

/// The ring step for a progress of 0 to 1.
pub fn ring_step(fraction: f32) -> u32 {
    let fraction = if fraction.is_nan() { 0.0 } else { fraction.clamp(0.0, 1.0) };
    (fraction * RING_STEPS as f32).floor() as u32
}

/// The tray icon during a transfer, as the sketch's `.tray[data-busy=true]`: the glyph at 72%
/// in `ink`, inside a ring that fills clockwise from the top in `accent` for ring step `step`
/// out of `RING_STEPS`, with the rest in `track` (red, green, blue and alpha). Pixels as
/// `bgra` gives them. The ring is the icon's full width and about a tenth of it thick, at
/// least a pixel, as the sketch's 2 px ring around its 20 px button.
pub fn bgra_busy(size: u32, ink: [u8; 3], accent: [u8; 3], track: [u8; 4], step: u32) -> Vec<u8> {
    let side = size as usize;
    let mut out = vec![0u8; side * side * 4];
    if size == 0 {
        return out;
    }
    let fraction = step.min(RING_STEPS) as f32 / RING_STEPS as f32;
    let outer = size as f32 / 2.0;
    let thickness = (size as f32 / 10.0).round().max(1.0);
    let inner = outer - thickness;
    let unit = VIEW_BOX / size as f32;
    let reach = STROKE_WIDTH / 2.0;
    let total = (SAMPLES * SAMPLES) as f32;
    let [ar, ag, ab] = accent.map(f32::from);
    let [tr, tg, tb, ta] = track.map(f32::from);
    let [ir, ig, ib] = ink.map(f32::from);
    for y in 0..size {
        for x in 0..size {
            // Premultiplied sums of the ring's samples, and the glyph's coverage.
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            let mut glyph = 0.0f32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    let (dx, dy) = (px - outer, py - outer);
                    let distance = (dx * dx + dy * dy).sqrt();
                    if distance >= inner && distance <= outer {
                        // Clockwise from the top, 0 to 1.
                        let turn = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU)
                            / std::f32::consts::TAU;
                        if turn < fraction {
                            r += ar;
                            g += ag;
                            b += ab;
                            a += 255.0;
                        } else {
                            let share = ta / 255.0;
                            r += tr * share;
                            g += tg * share;
                            b += tb * share;
                            a += ta;
                        }
                    }
                    // The glyph shrunk about the centre of the viewBox.
                    let vx = VIEW_BOX / 2.0 + (px * unit - VIEW_BOX / 2.0) / BUSY_SCALE;
                    let vy = VIEW_BOX / 2.0 + (py * unit - VIEW_BOX / 2.0) / BUSY_SCALE;
                    if inside(vx, vy, reach, 0.0) {
                        glyph += 1.0;
                    }
                }
            }
            let (r, g, b, a) = (r / total, g / total, b / total, a / total);
            let cover = glyph / total;
            // The glyph over the ring, premultiplied.
            let keep = 1.0 - cover;
            let (r, g, b) = (ir * cover + r * keep, ig * cover + g * keep, ib * cover + b * keep);
            let a = 255.0 * cover + a * keep;
            let index = (y as usize * side + x as usize) * 4;
            if a > 0.0 {
                let straight = |c: f32| (c * 255.0 / a).round().clamp(0.0, 255.0) as u8;
                out[index..index + 4].copy_from_slice(&[
                    straight(b),
                    straight(g),
                    straight(r),
                    a.round().clamp(0.0, 255.0) as u8,
                ]);
            }
        }
    }
    out
}

/// Whether the viewBox point `(x, y)` is within `reach` of a stroke, with the top arrow moved
/// down by `shift` and the bottom one up by as much.
fn inside(x: f32, y: f32, reach: f32, shift: f32) -> bool {
    let near = |strokes: &[&[(f32, f32)]], y: f32| {
        strokes.iter().any(|stroke| {
            stroke
                .windows(2)
                .any(|pair| distance_to_segment(x, y, pair[0], pair[1]) <= reach)
        })
    };
    near(&TOP_ARROW, y - shift) || near(&BOTTOM_ARROW, y + shift)
}

fn distance_to_segment(x: f32, y: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 {
        0.0
    } else {
        (((x - ax) * dx + (y - ay) * dy) / length).clamp(0.0, 1.0)
    };
    let (cx, cy) = (ax + t * dx, ay + t * dy);
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SM_CXSMICON` at 100%, 125%, 150%, 175% and 200%, and a large size.
    const SIZES: [u32; 6] = [16, 20, 24, 28, 32, 64];

    fn at(cover: &[u8], size: u32, x: u32, y: u32) -> u8 {
        cover[(y * size + x) as usize]
    }

    /// The pixel that holds the viewBox point `(vx, vy)`.
    fn pixel(size: u32, vx: f32, vy: f32) -> (u32, u32) {
        let unit = size as f32 / VIEW_BOX;
        ((vx * unit) as u32, (vy * unit) as u32)
    }

    #[test]
    fn strokes_are_solid_and_the_rest_is_clear() {
        for size in SIZES {
            let cover = coverage(size);
            assert_eq!(cover.len(), (size * size) as usize);
            // Down the middle of the top arrow's shaft, the ink adds up to the stroke's width,
            // rounded to whole pixels.
            let (x, _) = pixel(size, 9.0, 7.0);
            let (_, first) = pixel(size, 0.0, 5.5);
            let (_, last) = pixel(size, 0.0, 8.5);
            let ink: u32 = (first..=last)
                .map(|y| u32::from(at(&cover, size, x, y)))
                .sum();
            let width = ink as f32 / 255.0;
            let expected = (STROKE_WIDTH * size as f32 / VIEW_BOX).round().max(1.0);
            assert!(
                (width - expected).abs() < 0.2,
                "size {size}: shaft {width} px against {expected} px"
            );
            // Fitted to the grid, the shaft's rows are solid, with no grey row beside them.
            let rows: Vec<u8> = (first..=last).map(|y| at(&cover, size, x, y)).collect();
            assert!(
                rows.iter().all(|&alpha| alpha == 0 || alpha == 255),
                "size {size}: shaft rows {rows:?}"
            );
            // The corners and the gap between the arrows hold nothing.
            assert_eq!(at(&cover, size, 0, 0), 0, "size {size}");
            assert_eq!(at(&cover, size, size - 1, size - 1), 0, "size {size}");
            let (x, y) = pixel(size, 10.0, 10.0);
            assert_eq!(at(&cover, size, x, y), 0, "size {size}: centre");
        }
    }

    #[test]
    fn the_glyph_has_smooth_edges() {
        let cover = coverage(16);
        assert!(cover.iter().any(|&alpha| alpha > 0 && alpha < 255));
        assert!(cover.contains(&255));
    }

    #[test]
    fn the_two_arrows_mirror_each_other() {
        // The path turns into itself through half a turn about the viewBox centre, and the
        // fitting to the grid keeps that.
        for size in SIZES {
            let cover = coverage(size);
            for y in 0..size {
                for x in 0..size {
                    let here = i32::from(at(&cover, size, x, y));
                    let there = i32::from(at(&cover, size, size - 1 - x, size - 1 - y));
                    assert!(
                        (here - there).abs() <= 16,
                        "size {size}: ({x}, {y}) {here} against {there}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_glyph_covers_a_sensible_share_of_the_icon() {
        // Thin strokes, not a blob and not a speck: about 16% of the square in the sketch.
        for size in SIZES {
            let cover = coverage(size);
            let ink: u64 = cover.iter().map(|&alpha| u64::from(alpha)).sum();
            let share = ink as f64 / (255.0 * f64::from(size * size));
            assert!((0.08..0.22).contains(&share), "size {size}: {share}");
        }
    }

    #[test]
    fn pixels_are_in_windows_order_with_straight_alpha() {
        let cover = coverage(16);
        let pixels = bgra(16, [0x10, 0x20, 0x30]);
        assert_eq!(pixels.len(), 16 * 16 * 4);
        for (index, chunk) in pixels.chunks(4).enumerate() {
            assert_eq!(chunk, [0x30, 0x20, 0x10, cover[index]]);
        }
    }

    #[test]
    fn no_size_is_no_pixels() {
        assert!(coverage(0).is_empty());
        assert!(bgra(0, [0, 0, 0]).is_empty());
    }

    const INK: [u8; 3] = [0x1c, 0x1c, 0x1e];
    const ACCENT: [u8; 3] = [0x00, 0x67, 0xc0];
    const TRACK: [u8; 4] = [0, 0, 0, 20];

    fn pixel_at(pixels: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    fn accent_pixels(pixels: &[u8], size: u32, columns: std::ops::Range<u32>) -> usize {
        (0..size)
            .flat_map(|y| columns.clone().map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let [b, g, r, a] = pixel_at(pixels, size, x, y);
                a > 200 && [r, g, b] == ACCENT
            })
            .count()
    }

    #[test]
    fn ring_steps_cover_zero_to_one() {
        assert_eq!(ring_step(0.0), 0);
        assert_eq!(ring_step(-1.0), 0);
        assert_eq!(ring_step(f32::NAN), 0);
        assert_eq!(ring_step(0.5), RING_STEPS / 2);
        assert_eq!(ring_step(1.0), RING_STEPS);
        assert_eq!(ring_step(7.0), RING_STEPS);
        assert_eq!(ring_step(0.999), RING_STEPS - 1);
    }

    #[test]
    fn the_ring_fills_clockwise_from_the_top() {
        for size in SIZES {
            let empty = bgra_busy(size, INK, ACCENT, TRACK, 0);
            assert_eq!(accent_pixels(&empty, size, 0..size), 0, "size {size}");
            let half = bgra_busy(size, INK, ACCENT, TRACK, RING_STEPS / 2);
            let middle = size / 2;
            assert!(accent_pixels(&half, size, middle + 1..size) > 0, "size {size}: right half");
            assert_eq!(accent_pixels(&half, size, 0..middle - 1), 0, "size {size}: left half");
            let full = bgra_busy(size, INK, ACCENT, TRACK, RING_STEPS);
            assert!(accent_pixels(&full, size, 0..middle - 1) > 0, "size {size}: all round");
            // The ring sits at the edge: the top middle is accent, the corners clear.
            let [b, g, r, a] = pixel_at(&full, size, middle, 0);
            assert!(a > 128 && [r, g, b] == ACCENT, "size {size}: top {:?}", [r, g, b, a]);
            assert_eq!(pixel_at(&full, size, 0, 0)[3], 0, "size {size}");
        }
    }

    #[test]
    fn the_busy_glyph_is_smaller_and_clear_of_the_ring() {
        for size in SIZES {
            let busy = bgra_busy(size, INK, ACCENT, [0, 0, 0, 0], 0);
            let ink: u64 = busy.chunks(4).map(|pixel| u64::from(pixel[3])).sum();
            let plain: u64 = coverage(size).iter().map(|&alpha| u64::from(alpha)).sum();
            let ratio = ink as f64 / plain as f64;
            // Strokes shrink with the glyph, so the ink is near 0.72 squared of the plain one,
            // whose strokes are rounded to whole pixels.
            assert!((0.35..0.85).contains(&ratio), "size {size}: {ratio}");
            // With a clear track, nothing is drawn in the ring's band at the left and right.
            let middle = size / 2;
            for x in [0, size - 1] {
                assert_eq!(pixel_at(&busy, size, x, middle)[3], 0, "size {size}, x {x}");
            }
            assert!(busy.chunks(4).all(|pixel| pixel[3] == 0 || pixel[..3] == [INK[2], INK[1], INK[0]]));
        }
    }

    #[test]
    fn the_busy_icon_is_symmetric_about_the_centre_when_full() {
        let size = 32;
        let full = bgra_busy(size, INK, ACCENT, TRACK, RING_STEPS);
        for y in 0..size {
            for x in 0..size {
                let here = i32::from(pixel_at(&full, size, x, y)[3]);
                let there = i32::from(pixel_at(&full, size, size - 1 - x, size - 1 - y)[3]);
                assert!((here - there).abs() <= 24, "({x}, {y}) {here} against {there}");
            }
        }
    }
}
