//! How a drawer turns a display list into pixels: the rules Direct2D on Windows and
//! `tools/render-panel` on this Mac share, so both draw the same edges, outlines, tiles and
//! baselines, and the rules have tests that run here.
//!
//! Functions that take a `scale` work in device pixels, the display list's DIPs times the
//! scale. A drawer that works in DIPs, as Direct2D does at the window's DPI, divides by the
//! scale again.

use crate::display::{Bounds, Color, DisplayList, Shape, Text};

/// The scale of a window at `dpi`. 96 DPI is 100%.
pub fn scale(dpi: u32) -> f32 {
    dpi.max(1) as f32 / 96.0
}

/// `bounds` in device pixels, every edge on a whole pixel and at least one pixel wide and
/// tall, as a browser draws a box. A 1-DIP line stays one sharp line at any scale.
pub fn snap(bounds: Bounds, scale: f32) -> Bounds {
    let left = (bounds.x * scale).round();
    let top = (bounds.y * scale).round();
    let right = (bounds.right() * scale).round().max(left + 1.0);
    let bottom = (bounds.bottom() * scale).round().max(top + 1.0);
    Bounds::new(left, top, right - left, bottom - top)
}

/// A pixel rectangle back in DIPs, for a drawer whose target applies the scale itself.
pub fn to_dips(pixels: Bounds, scale: f32) -> Bounds {
    Bounds::new(
        pixels.x / scale,
        pixels.y / scale,
        pixels.width / scale,
        pixels.height / scale,
    )
}

/// The rounded rectangle a stroke runs along, in device pixels: the line sits inside the
/// shape's snapped bounds, as a CSS border does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    /// The path the centre of the line follows.
    pub path: Bounds,
    pub radius: f32,
    /// At least one device pixel, so a hairline never fades out.
    pub width: f32,
    pub color: Color,
    pub dashed: bool,
}

/// Dashes and gaps, in line widths. Chrome draws a dashed border about this way.
pub const DASH: [f32; 2] = [3.0, 3.0];

/// The outline of `shape` at `scale`, or none when it has no stroke or no room for one.
pub fn outline(shape: &Shape, scale: f32) -> Option<Outline> {
    let stroke = shape.stroke?;
    let rect = snap(shape.bounds, scale);
    let width = (stroke.width * scale).max(1.0);
    let half = width / 2.0;
    if rect.width <= width || rect.height <= width {
        return None;
    }
    Some(Outline {
        path: Bounds::new(rect.x + half, rect.y + half, rect.width - width, rect.height - width),
        radius: (shape.radius * scale - half).max(0.0),
        width,
        color: stroke.color,
        dashed: stroke.dashed,
    })
}

/// The ring around a preview tile, in device pixels: one DIP wider than the tile on every
/// side, filled before the tile goes on top.
pub fn ring(tile: Bounds, radius: f32, scale: f32) -> (Bounds, f32) {
    let rect = snap(tile, scale);
    let bounds = Bounds::new(
        rect.x - scale,
        rect.y - scale,
        rect.width + 2.0 * scale,
        rect.height + 2.0 * scale,
    );
    (bounds, (radius + 1.0) * scale)
}

/// One of the sketch's placeholder thumbnails: a CSS `linear-gradient` angle in degrees, its
/// two colours, and where the first one stops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placeholder {
    pub angle: f32,
    pub first: Color,
    pub second: Color,
    pub stop: f32,
}

const PLACEHOLDERS: [Placeholder; 3] = [
    Placeholder {
        angle: 140.0,
        first: Color::rgb(0x7f, 0x9a, 0xa8),
        second: Color::rgb(0x46, 0x5b, 0x66),
        stop: 0.0,
    },
    Placeholder {
        angle: 140.0,
        first: Color::rgb(0xc8, 0xb3, 0x94),
        second: Color::rgb(0x8a, 0x74, 0x58),
        stop: 0.0,
    },
    Placeholder {
        angle: 160.0,
        first: Color::rgb(0x9d, 0xb0, 0xa0),
        second: Color::rgb(0x5d, 0x75, 0x62),
        stop: 0.1,
    },
];

/// The placeholder for tile `slot`. A slot past the sketch's three takes the last one.
pub fn placeholder(slot: u8) -> Placeholder {
    PLACEHOLDERS[usize::from(slot.min(2))]
}

/// Where a CSS gradient at `angle` degrees starts and ends over `rect`: a line through the
/// centre, long enough that its ends just reach the corners. 0 degrees points up, 90 right.
pub fn gradient_line(rect: Bounds, angle: f32) -> ((f32, f32), (f32, f32)) {
    let radians = angle.to_radians();
    let (dx, dy) = (radians.sin(), -radians.cos());
    let length = (rect.width * dx).abs() + (rect.height * dy).abs();
    let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    (
        (cx - dx * length / 2.0, cy - dy * length / 2.0),
        (cx + dx * length / 2.0, cy + dy * length / 2.0),
    )
}

/// A font's vertical metrics in its design units, as `DWRITE_FONT_METRICS` and a TrueType
/// `hhea` table give them. Both are positive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub ascent: f32,
    pub descent: f32,
    pub units_per_em: f32,
}

/// The baseline of `text` in device pixels from the top of the panel, or in DIPs at scale 1.
/// CSS centres the font's ascent plus descent in the line box.
pub fn baseline(text: &Text, metrics: Metrics, scale: f32) -> f32 {
    let size = text.font.size;
    let content = (metrics.ascent + metrics.descent) * size / metrics.units_per_em;
    let em = size * scale / metrics.units_per_em;
    (text.y + (text.line - content) / 2.0) * scale + metrics.ascent * em
}

/// What a window shows, and whether it needs painting again. It changes only when the content
/// or the scale does, so a drawer that asks it first paints on change and never on a timer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    list: DisplayList,
    scale: Option<f32>,
}

impl Frame {
    pub fn list(&self) -> &DisplayList {
        &self.list
    }

    /// Takes new content. True when it differs from what was on show, so the window needs a
    /// paint.
    pub fn set_list(&mut self, list: DisplayList) -> bool {
        if self.list == list {
            return false;
        }
        self.list = list;
        true
    }

    /// Takes the window's scale. True when it changed, so the window needs a paint at the new
    /// scale, with the same content: text is laid out in DIPs and needs no new layout.
    pub fn set_scale(&mut self, scale: f32) -> bool {
        if self.scale == Some(scale) {
            return false;
        }
        self.scale = Some(scale);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Font, Item, Stroke, Weight};

    #[test]
    fn scale_follows_the_dpi() {
        assert_eq!(scale(96), 1.0);
        assert_eq!(scale(120), 1.25);
        assert_eq!(scale(144), 1.5);
        assert_eq!(scale(192), 2.0);
        assert_eq!(scale(0), 1.0 / 96.0);
    }

    #[test]
    fn snapping_keeps_a_one_dip_line_whole_at_every_scale() {
        for dpi in [96, 120, 144, 192] {
            let s = scale(dpi);
            let line = snap(Bounds::new(0.0, 286.2, 340.0, 1.0), s);
            assert_eq!(line.y, line.y.round(), "{dpi}");
            assert!(line.height >= 1.0 && line.height == line.height.round(), "{dpi}");
            assert_eq!(line.width, (340.0 * s).round(), "{dpi}");
        }
        let line = snap(Bounds::new(0.0, 286.2, 340.0, 1.0), 2.0);
        assert_eq!((line.y, line.bottom()), (572.0, 574.0));
        let thin = snap(Bounds::new(0.0, 0.3, 10.0, 0.2), 1.0);
        assert_eq!(thin.height, 1.0);
    }

    #[test]
    fn snapped_pixels_go_back_to_dips_that_land_on_pixels() {
        for dpi in [96, 120, 144, 192] {
            let s = scale(dpi);
            let dips = to_dips(snap(Bounds::new(14.3, 47.7, 311.1, 32.0), s), s);
            for edge in [dips.x, dips.y, dips.right(), dips.bottom()] {
                let pixels = edge * s;
                assert!((pixels - pixels.round()).abs() < 1e-3, "{dpi}: {pixels}");
            }
        }
    }

    fn shape(width: f32, dashed: bool) -> Shape {
        Shape {
            bounds: Bounds::new(14.0, 40.0, 312.0, 57.0),
            radius: 4.0,
            fill: None,
            stroke: Some(Stroke {
                width,
                color: Color::rgb(1, 2, 3),
                dashed,
            }),
        }
    }

    #[test]
    fn an_outline_sits_inside_the_shape() {
        let line = outline(&shape(1.5, true), 2.0).unwrap();
        assert_eq!(line.width, 3.0);
        assert_eq!(line.path, Bounds::new(29.5, 81.5, 621.0, 111.0));
        assert_eq!(line.radius, 6.5);
        assert!(line.dashed);
    }

    #[test]
    fn a_hairline_outline_stays_one_pixel() {
        let line = outline(&shape(0.5, false), 1.0).unwrap();
        assert_eq!(line.width, 1.0);
        assert_eq!(line.path.x, 14.5);
        let mut plain = shape(1.0, false);
        plain.stroke = None;
        assert_eq!(outline(&plain, 1.0), None);
        let mut tiny = shape(1.0, false);
        tiny.bounds = Bounds::new(0.0, 0.0, 1.0, 1.0);
        assert_eq!(outline(&tiny, 1.0), None);
    }

    #[test]
    fn the_ring_is_one_dip_outside_the_tile() {
        let (bounds, radius) = ring(Bounds::new(10.0, 10.0, 48.0, 48.0), 7.0, 1.5);
        assert_eq!(bounds, Bounds::new(13.5, 13.5, 75.0, 75.0));
        assert_eq!(radius, 12.0);
    }

    #[test]
    fn placeholders_follow_the_sketch() {
        assert_eq!(placeholder(0).first, Color::rgb(0x7f, 0x9a, 0xa8));
        assert_eq!(placeholder(2).stop, 0.1);
        assert_eq!(placeholder(9), placeholder(2));
    }

    #[test]
    fn a_gradient_line_reaches_the_corners() {
        // 180 degrees runs straight down the box.
        let ((x0, y0), (x1, y1)) = gradient_line(Bounds::new(0.0, 0.0, 40.0, 20.0), 180.0);
        assert!((x0 - 20.0).abs() < 1e-4 && (x1 - 20.0).abs() < 1e-4);
        assert!(y0.abs() < 1e-4 && (y1 - 20.0).abs() < 1e-4);
        // 90 degrees runs left to right.
        let ((x0, _), (x1, _)) = gradient_line(Bounds::new(0.0, 0.0, 40.0, 20.0), 90.0);
        assert!(x0.abs() < 1e-4 && (x1 - 40.0).abs() < 1e-4);
        // At 140 degrees the line is longer than either side of a square.
        let ((x0, y0), (x1, y1)) = gradient_line(Bounds::new(0.0, 0.0, 48.0, 48.0), 140.0);
        let length = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        assert!(length > 48.0 && length < 48.0 * 2f32.sqrt());
    }

    #[test]
    fn the_baseline_centres_ascent_and_descent_in_the_line_box() {
        let text = Text {
            x: 0.0,
            y: 100.0,
            line: 20.3,
            width: 50.0,
            font: Font {
                size: 14.0,
                weight: Weight::Regular,
            },
            color: Color::rgb(0, 0, 0),
            text: "Ab".to_owned(),
        };
        // Segoe UI: ascent 2210 and descent 514 of 2048 units.
        let metrics = Metrics {
            ascent: 2210.0,
            descent: 514.0,
            units_per_em: 2048.0,
        };
        let (ascent, descent) = (2210.0 / 2048.0 * 14.0, 514.0 / 2048.0 * 14.0);
        let top = baseline(&text, metrics, 1.0) - ascent;
        assert!((top - (100.0 + (20.3 - ascent - descent) / 2.0)).abs() < 1e-4);
        // Equal space above the ascent and below the descent.
        let below = 100.0 + 20.3 - (baseline(&text, metrics, 1.0) + descent);
        assert!((below - (top - 100.0)).abs() < 1e-4);
        // In device pixels it scales with the panel.
        let pixels = baseline(&text, metrics, 1.5);
        assert!((pixels - baseline(&text, metrics, 1.0) * 1.5).abs() < 1e-3);
    }

    #[test]
    fn a_frame_paints_only_on_change() {
        let mut frame = Frame::default();
        assert!(frame.set_scale(1.25));
        assert!(!frame.set_scale(1.25));
        assert!(frame.set_scale(1.5));
        let list = DisplayList {
            width: 340.0,
            height: 312.0,
            items: vec![Item::Shape(shape(1.0, false))],
            nodes: Vec::new(),
        };
        assert!(frame.set_list(list.clone()));
        assert!(!frame.set_list(list.clone()));
        assert_eq!(frame.list(), &list);
        let mut taller = list;
        taller.height = 400.0;
        assert!(frame.set_list(taller));
    }
}
