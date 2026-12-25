//! Draws a display list into a tiny-skia pixmap: the panel's backdrop colour where Windows puts
//! its material, then each item. Rectangle edges snap to device pixels, as a browser's do.

use std::path::Path;

use osprey_ui::display::{self, Bounds, DisplayList, Font, Item, Measure, Weight};
use osprey_ui::draw;
use osprey_ui::glyph::{Cap, Glyph, Part, VIEW_BOX};
use osprey_ui::panel::Palette;
use osprey_ui::tray::Theme;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path as SkPath,
    PathBuilder, Pixmap, Point, Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::font::{Face, FontError, face_offsets};

/// The sketch's Windows `--radius-panel`.
const PANEL_RADIUS: f32 = 8.0;
/// Bezier handle length for a quarter circle.
const KAPPA: f32 = 0.552_284_8;

/// One face per weight. A weight with no face of its own gets the nearest lighter face,
/// emboldened by a stroke.
pub struct Fonts {
    faces: Vec<Face>,
    /// For Regular, Medium and Semibold: the face, and how many weight steps it lacks.
    pick: [(usize, u16); 3],
}

impl Fonts {
    pub fn load(path: &Path) -> Result<Fonts, FontError> {
        let data = std::fs::read(path).map_err(|e| FontError::from(e.to_string()))?;
        let mut faces = Vec::new();
        for offset in face_offsets(&data)? {
            let face = Face::parse(data.clone(), offset)?;
            if !face.italic {
                faces.push(face);
            }
        }
        if faces.is_empty() {
            return Err(FontError::from("no upright face".to_owned()));
        }
        let choose = |wanted: u16| {
            let best = faces
                .iter()
                .enumerate()
                .min_by_key(|(_, face)| {
                    let distance = (i32::from(face.weight) - i32::from(wanted)).unsigned_abs();
                    // Prefer a lighter face, which a stroke can make heavier.
                    (distance, face.weight > wanted)
                })
                .map(|(index, _)| index)
                .unwrap_or(0);
            (best, wanted.saturating_sub(faces[best].weight))
        };
        let pick = [
            choose(Weight::Regular.value()),
            choose(Weight::Medium.value()),
            choose(Weight::Semibold.value()),
        ];
        Ok(Fonts { faces, pick })
    }

    fn face(&self, weight: Weight) -> (&Face, u16) {
        let (index, missing) = match weight {
            Weight::Regular => self.pick[0],
            Weight::Medium => self.pick[1],
            Weight::Semibold => self.pick[2],
        };
        (&self.faces[index], missing)
    }
}

impl Measure for Fonts {
    fn width(&self, text: &str, font: Font) -> f32 {
        let (face, _) = self.face(font.weight);
        // Format characters such as a name's isolates draw nothing and take no width, as in
        // DirectWrite.
        let units: f32 = text
            .chars()
            .filter(|c| !display::is_format_control(*c))
            .map(|c| face.advance(face.glyph(c)))
            .sum();
        units * font.size / face.units_per_em()
    }
}

fn color(c: display::Color) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, c.a)
}

fn paint(c: display::Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color(c));
    paint.anti_alias = true;
    paint
}

/// Bounds in device pixels, edges snapped to whole pixels.
fn snapped(bounds: Bounds, scale: f32) -> Option<Rect> {
    rect(draw::snap(bounds, scale))
}

fn rect(bounds: Bounds) -> Option<Rect> {
    Rect::from_xywh(bounds.x, bounds.y, bounds.width, bounds.height)
}

fn rounded(rect: Rect, radius: f32) -> Option<SkPath> {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    let mut pb = PathBuilder::new();
    if r <= 0.0 {
        pb.push_rect(rect);
        return pb.finish();
    }
    let (l, t, rt, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let k = r * KAPPA;
    pb.move_to(l + r, t);
    pb.line_to(rt - r, t);
    pb.cubic_to(rt - r + k, t, rt, t + r - k, rt, t + r);
    pb.line_to(rt, b - r);
    pb.cubic_to(rt, b - r + k, rt - r + k, b, rt - r, b);
    pb.line_to(l + r, b);
    pb.cubic_to(l + r - k, b, l, b - r + k, l, b - r);
    pb.line_to(l, t + r);
    pb.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
    pb.close();
    pb.finish()
}

pub fn draw(
    list: &DisplayList,
    theme: Theme,
    palette: &Palette,
    fonts: &Fonts,
    scale: f32,
) -> Result<Pixmap, String> {
    let width = (list.width * scale).ceil() as u32;
    let height = (list.height * scale).ceil() as u32;
    let mut pixmap = Pixmap::new(width, height).ok_or("empty panel")?;

    // The backdrop's colour without its transparency, and the sketch's bright inner edge.
    let [r, g, b] = theme.panel();
    let whole = Rect::from_xywh(0.0, 0.0, width as f32, height as f32).ok_or("empty panel")?;
    if let Some(path) = rounded(whole, PANEL_RADIUS * scale) {
        pixmap.fill_path(&path, &paint(display::Color::rgb(r, g, b)), FillRule::Winding,
            Transform::identity(), None);
        let edge = Stroke {
            width: 0.5 * scale,
            ..Stroke::default()
        };
        let inner = whole.inset(0.25 * scale, 0.25 * scale).unwrap_or(whole);
        if let Some(path) = rounded(inner, PANEL_RADIUS * scale - 0.25 * scale) {
            pixmap.stroke_path(&path, &paint(palette.panel_edge), &edge, Transform::identity(),
                None);
        }
    }

    for item in &list.items {
        match item {
            Item::Shape(shape) => draw_shape(&mut pixmap, shape, scale),
            Item::Text(text) => draw_text(&mut pixmap, text, fonts, scale),
            Item::Icon(icon) => draw_icon(&mut pixmap, icon, scale),
            Item::Tile(tile) => draw_tile(&mut pixmap, tile, scale),
        }
    }
    Ok(pixmap)
}

fn draw_shape(pixmap: &mut Pixmap, shape: &display::Shape, scale: f32) {
    let Some(rect) = snapped(shape.bounds, scale) else {
        return;
    };
    if let Some(fill) = shape.fill
        && let Some(path) = rounded(rect, shape.radius * scale)
    {
        pixmap.fill_path(&path, &paint(fill), FillRule::Winding, Transform::identity(), None);
    }
    if let Some(line) = draw::outline(shape, scale)
        && let Some(inner) = self::rect(line.path)
        && let Some(path) = rounded(inner, line.radius)
    {
        let dash = if line.dashed {
            StrokeDash::new(draw::DASH.iter().map(|share| share * line.width).collect(), 0.0)
        } else {
            None
        };
        let style = Stroke {
            width: line.width,
            dash,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(line.color), &style, Transform::identity(), None);
    }
}

/// Appends one TrueType contour: quadratic splines where two off-curve points imply an
/// on-curve point between them.
fn push_contour(pb: &mut PathBuilder, points: &[(f32, f32, bool)]) {
    if points.len() < 2 {
        return;
    }
    let mid =
        |a: (f32, f32, bool), b: (f32, f32, bool)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0, true);
    let mut ordered: Vec<(f32, f32, bool)> = match points.iter().position(|p| p.2) {
        Some(start) => points[start..].iter().chain(&points[..start]).copied().collect(),
        None => {
            let mut all = vec![mid(points[points.len() - 1], points[0])];
            all.extend_from_slice(points);
            all
        }
    };
    ordered.push(ordered[0]);
    pb.move_to(ordered[0].0, ordered[0].1);
    let mut control: Option<(f32, f32, bool)> = None;
    for &point in &ordered[1..] {
        match (point.2, control) {
            (true, Some(c)) => {
                pb.quad_to(c.0, c.1, point.0, point.1);
                control = None;
            }
            (true, None) => pb.line_to(point.0, point.1),
            (false, Some(c)) => {
                let m = mid(c, point);
                pb.quad_to(c.0, c.1, m.0, m.1);
                control = Some(point);
            }
            (false, None) => control = Some(point),
        }
    }
    pb.close();
}

fn draw_text(pixmap: &mut Pixmap, text: &display::Text, fonts: &Fonts, scale: f32) {
    let (face, missing) = fonts.face(text.font.weight);
    let units = face.units_per_em();
    let em = text.font.size * scale / units;
    let metrics = draw::Metrics {
        ascent: face.ascender,
        descent: -face.descender,
        units_per_em: units,
    };
    let baseline = draw::baseline(text, metrics, scale);
    let mut pen = text.x * scale;
    let mut pb = PathBuilder::new();
    for c in text.text.chars().filter(|c| !display::is_format_control(*c)) {
        let glyph = face.glyph(c);
        for contour in face.outline(glyph) {
            let points: Vec<_> = contour
                .iter()
                .map(|p| (pen + p.x * em, baseline - p.y * em, p.on_curve))
                .collect();
            push_contour(&mut pb, &points);
        }
        pen += face.advance(glyph) * em;
    }
    let Some(path) = pb.finish() else {
        return;
    };
    let ink = paint(text.color);
    pixmap.fill_path(&path, &ink, FillRule::Winding, Transform::identity(), None);
    if missing > 0 {
        // About 1.5% of the em per 100 of weight the face lacks.
        let stroke = Stroke {
            width: text.font.size * scale * 0.015 * f32::from(missing) / 100.0,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &ink, &stroke, Transform::identity(), None);
    }
}

fn icon_path(glyph: Glyph) -> Option<SkPath> {
    let mut pb = PathBuilder::new();
    for part in glyph.parts() {
        match *part {
            Part::Line { points, closed } => {
                let Some(&(x, y)) = points.first() else {
                    continue;
                };
                pb.move_to(x, y);
                for &(x, y) in &points[1..] {
                    pb.line_to(x, y);
                }
                if closed {
                    pb.close();
                }
            }
            Part::Rect {
                x,
                y,
                width,
                height,
                radius,
            } => {
                if let Some(rect) = Rect::from_xywh(x, y, width, height)
                    && let Some(path) = rounded(rect, radius)
                {
                    pb.push_path(&path);
                }
            }
            Part::Circle { cx, cy, r } => pb.push_circle(cx, cy, r),
        }
    }
    pb.finish()
}

fn draw_icon(pixmap: &mut Pixmap, icon: &display::Icon, scale: f32) {
    let Some(path) = icon_path(icon.glyph) else {
        return;
    };
    let unit = icon.bounds.width / VIEW_BOX * scale;
    let transform = Transform::from_row(unit, 0.0, 0.0, unit, icon.bounds.x * scale,
        icon.bounds.y * scale);
    let stroke = Stroke {
        width: icon.glyph.stroke_width(),
        line_cap: match icon.glyph.cap() {
            Cap::Butt => LineCap::Butt,
            Cap::Round => LineCap::Round,
        },
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint(icon.color), &stroke, transform, None);
}

fn draw_tile(pixmap: &mut Pixmap, tile: &display::Tile, scale: f32) {
    let Some(rect) = snapped(tile.bounds, scale) else {
        return;
    };
    // The 1-DIP ring outside the tile.
    let (ring, ring_radius) = draw::ring(tile.bounds, tile.radius, scale);
    if let Some(outer) = self::rect(ring)
        && let Some(path) = rounded(outer, ring_radius)
    {
        pixmap.fill_path(&path, &paint(tile.edge), FillRule::Winding, Transform::identity(),
            None);
    }
    // This tool decodes no JPEG, so a preview draws as a plain tile here.
    if tile.fill != display::TileFill::Sample {
        if let Some(path) = rounded(rect, tile.radius * scale) {
            pixmap.fill_path(&path, &paint(tile.plain), FillRule::Winding, Transform::identity(),
                None);
        }
        return;
    }
    let look = draw::placeholder(tile.slot);
    let pixels = Bounds::new(rect.left(), rect.top(), rect.width(), rect.height());
    let ((x0, y0), (x1, y1)) = draw::gradient_line(pixels, look.angle);
    let start = Point::from_xy(x0, y0);
    let end = Point::from_xy(x1, y1);
    let stops = vec![
        GradientStop::new(look.stop, color(look.first)),
        GradientStop::new(1.0, color(look.second)),
    ];
    let Some(shader) =
        LinearGradient::new(start, end, stops, SpreadMode::Pad, Transform::identity())
    else {
        return;
    };
    let gradient = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    if let Some(path) = rounded(rect, tile.radius * scale) {
        pixmap.fill_path(&path, &gradient, FillRule::Winding, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapping_keeps_a_one_dip_line_whole() {
        let rect = snapped(Bounds::new(0.0, 286.2, 340.0, 1.0), 2.0).unwrap();
        assert_eq!((rect.top(), rect.bottom()), (572.0, 574.0));
        let thin = snapped(Bounds::new(0.0, 0.3, 10.0, 0.2), 1.0).unwrap();
        assert_eq!(thin.height(), 1.0);
    }

    #[test]
    fn a_contour_of_only_off_curve_points_closes() {
        let mut pb = PathBuilder::new();
        push_contour(&mut pb, &[(0.0, 0.0, false), (10.0, 0.0, false), (10.0, 10.0, false)]);
        assert!(pb.finish().is_some());
    }

    #[test]
    fn every_glyph_has_a_path() {
        for glyph in Glyph::ALL {
            assert!(icon_path(glyph).is_some(), "{glyph:?}");
        }
    }

    #[test]
    fn reads_a_system_font_when_there_is_one() {
        let path = Path::new(crate::DEFAULT_FONT);
        if !path.exists() {
            return;
        }
        let fonts = Fonts::load(path).unwrap();
        let font = Font {
            size: 14.0,
            weight: Weight::Regular,
        };
        let narrow = fonts.width("i", font);
        let wide = fonts.width("W", font);
        assert!(narrow > 0.0 && wide > narrow);
        assert_eq!(fonts.width("", font), 0.0);
        let (face, _) = fonts.face(Weight::Regular);
        for c in ['ş', 'ğ', 'İ', 'ı', 'ö', '…', '’'] {
            let glyph = face.glyph(c);
            assert_ne!(glyph, 0, "{c}");
            assert!(!face.outline(glyph).is_empty(), "{c}");
        }
    }
}
