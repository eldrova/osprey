//! Draws an `osprey_ui` display list into the flyout with Direct2D, and measures and draws its text
//! with DirectWrite. The rules for edges, outlines, tiles and baselines come from `osprey_ui::draw`,
//! which `tools/render-panel` follows too, so the PNGs on the Mac show what this draws.
//!
//! The render target works in DIPs at the window's DPI, so Direct2D scales everything, and
//! rectangle edges are snapped to device pixels first. Nothing here runs on a timer: the window
//! procedure calls `paint` from `WM_PAINT` only.

use std::cell::RefCell;
use std::rc::Rc;

use osprey_ui::Language;
use osprey_ui::display::{self, Bounds, Color, DisplayList, Font, Item, Measure, Weight};
use osprey_ui::draw::{self, Metrics};
use osprey_ui::glyph::{Cap, Glyph, Part, VIEW_BOX};
use osprey_ui::preview::Pixels;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_CAP_STYLE, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN, D2D1_LINE_JOIN_MITER, D2D1_LINE_JOIN_ROUND,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteFontCollection, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{BOOL, PCWSTR};
use windows_numerics::{Matrix3x2, Vector2};

/// The sketch's `--font` for Windows, in order. The first one the system has is used.
const FAMILIES: [&str; 2] = ["Segoe UI Variable Text", "Segoe UI"];
/// The box a measured text lays out in: far wider than any panel text, and finite.
const LAYOUT_LIMIT: f32 = 100_000.0;
/// Segoe UI's own metrics, for a font whose metrics cannot be read.
const FALLBACK_METRICS: Metrics = Metrics {
    ascent: 2210.0,
    descent: 514.0,
    units_per_em: 2048.0,
};

/// What a paint did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Painted {
    /// The list is on screen, at `scale`.
    Done { scale: f32 },
    /// The graphics device went away after the target had drawn. The target is dropped, and
    /// one more paint makes a new one.
    Lost,
    /// Nothing drawn: no target could be made, or drawing failed another way. Painting again
    /// would fail the same way, so the caller does not ask for it.
    Skipped,
}

/// DirectWrite and the font choice are made once, because layout sizes the panel before it
/// opens. The Direct2D factory, its stroke styles and icon outlines, the render target and its
/// brush are made on the first paint after a show and dropped on hide: the factory keeps the
/// graphics device its first target made, with the display driver loaded, so dropping only the
/// target gave nothing back.
pub struct Renderer {
    graphics: Option<Graphics>,
    fonts: Fonts,
    target: Option<Target>,
    /// The preview of the Ask on show, which its tiles draw.
    preview: Option<Rc<Pixels>>,
}

/// The Direct2D factory and what belongs to it.
struct Graphics {
    factory: ID2D1Factory,
    strokes: Strokes,
    glyphs: Vec<(Glyph, Option<ID2D1PathGeometry>)>,
}

impl Graphics {
    fn new() -> Option<Graphics> {
        // SAFETY: a documented factory type and no options.
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let strokes = Strokes {
            round: stroke_style(&factory, D2D1_CAP_STYLE_ROUND, D2D1_LINE_JOIN_ROUND, false)?,
            butt: stroke_style(&factory, D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_ROUND, false)?,
            border: stroke_style(&factory, D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_MITER, false)?,
            dashed: stroke_style(&factory, D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_MITER, true)?,
        };
        Some(Graphics { factory, strokes, glyphs: Vec::new() })
    }
}

struct Target {
    target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    size: D2D_SIZE_U,
    /// Whether it ever finished a frame. A device loss on a target that never drew is not
    /// retried, so a broken driver cannot keep the app painting.
    drawn: bool,
    /// `Renderer::preview` on this device, made at its first tile.
    preview: Option<ID2D1Bitmap>,
}

struct Strokes {
    /// Round caps and joins: most icons.
    round: ID2D1StrokeStyle,
    /// Flat caps and round joins: the file and clipboard icons, as SVG's default cap.
    butt: ID2D1StrokeStyle,
    /// A box's solid border.
    border: ID2D1StrokeStyle,
    /// A box's dashed border, the drop zone.
    dashed: ID2D1StrokeStyle,
}

impl Renderer {
    /// None when Direct2D or DirectWrite is missing. The flyout then shows its backdrop only.
    pub fn new(language: Language) -> Option<Renderer> {
        Some(Renderer {
            graphics: Some(Graphics::new()?),
            fonts: Fonts::new(language)?,
            target: None,
            preview: None,
        })
    }

    /// The preview the Ask on show carries, or None. A new one replaces the device's copy.
    /// Returns whether it changed, since the display list may not.
    pub fn set_preview(&mut self, preview: Option<Rc<Pixels>>) -> bool {
        let same = match (&self.preview, &preview) {
            (Some(old), Some(new)) => Rc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.preview = preview;
            if let Some(target) = self.target.as_mut() {
                target.preview = None;
            }
        }
        !same
    }

    /// DirectWrite's text widths, for layout.
    pub fn measure(&self) -> &dyn Measure {
        &self.fonts
    }

    /// Lets go of the graphics device while the flyout is hidden, so an idle app holds none:
    /// the target, then the factory that keeps the device.
    pub fn release_target(&mut self) {
        self.target = None;
        self.graphics = None;
    }

    /// Draws `list` over the whole client area at `dpi`, on a clear of `background`, or of
    /// transparent black where the system backdrop shows through. Without a `dpi` it takes the
    /// window's.
    pub fn paint(
        &mut self,
        hwnd: HWND,
        list: &DisplayList,
        dpi: Option<u32>,
        background: Option<Color>,
    ) -> Painted {
        // SAFETY: a window this thread owns.
        let dpi = match dpi.unwrap_or_else(|| unsafe { GetDpiForWindow(hwnd) }) {
            0 => 96,
            dpi => dpi,
        };
        let scale = draw::scale(dpi);
        let mut client = RECT::default();
        // SAFETY: a window this thread owns, and a valid RECT.
        if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
            return Painted::Skipped;
        }
        let size = D2D_SIZE_U {
            width: u32::try_from(client.right - client.left).unwrap_or(0),
            height: u32::try_from(client.bottom - client.top).unwrap_or(0),
        };
        if size.width == 0 || size.height == 0 {
            return Painted::Skipped;
        }
        if self.graphics.is_none() {
            self.graphics = Graphics::new();
        }
        let Some(graphics) = self.graphics.as_ref() else {
            return Painted::Skipped;
        };
        if self.target.is_none() {
            self.target = make_target(&graphics.factory, hwnd, size);
        }
        let Some(target) = self.target.as_mut() else {
            return Painted::Skipped;
        };
        if target.size != size {
            // SAFETY: a size of the window's client area.
            if unsafe { target.target.Resize(&size) }.is_err() {
                self.target = None;
                return Painted::Skipped;
            }
            target.size = size;
        }
        // A second reference to the same target, so the items below can borrow `self`.
        let target = target.target.clone();
        // SAFETY: plain values on a live target. Every call between BeginDraw and EndDraw
        // records into the frame, and errors surface at EndDraw.
        let result = unsafe {
            target.SetDpi(dpi as f32, dpi as f32);
            target.BeginDraw();
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.SetTransform(&Matrix3x2::identity());
            let clear = background.map(color).unwrap_or_default();
            target.Clear(Some(&clear));
            self.items(list, scale);
            target.EndDraw(None, None)
        };
        match result {
            Ok(()) => {
                if let Some(target) = self.target.as_mut() {
                    target.drawn = true;
                }
                Painted::Done { scale }
            }
            Err(error) if error.code() == D2DERR_RECREATE_TARGET => {
                let drawn = self.target.take().is_some_and(|target| target.drawn);
                if drawn { Painted::Lost } else { Painted::Skipped }
            }
            Err(_) => Painted::Skipped,
        }
    }

    /// Records every item. Runs between BeginDraw and EndDraw.
    fn items(&mut self, list: &DisplayList, scale: f32) {
        for item in &list.items {
            match item {
                Item::Shape(shape) => self.shape(shape, scale),
                Item::Text(text) => self.text(text),
                Item::Icon(icon) => self.icon(icon),
                Item::Tile(tile) => {
                    let bitmap = match tile.fill {
                        display::TileFill::Preview => self.preview_bitmap(),
                        _ => None,
                    };
                    self.tile(tile, scale, bitmap.as_ref());
                }
            }
        }
    }

    fn target(&self) -> Option<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        self.target.as_ref().map(|target| (&target.target, &target.brush))
    }

    fn shape(&self, shape: &display::Shape, scale: f32) {
        let Some((target, brush)) = self.target() else {
            return;
        };
        if let Some(fill) = shape.fill {
            let bounds = draw::to_dips(draw::snap(shape.bounds, scale), scale);
            // SAFETY: plain values on a live target inside BeginDraw.
            unsafe {
                brush.SetColor(&color(fill));
                target.FillRoundedRectangle(&rounded(bounds, shape.radius), brush);
            }
        }
        if let Some(line) = draw::outline(shape, scale)
            && let Some(strokes) = self.strokes()
        {
            let path = draw::to_dips(line.path, scale);
            let style = if line.dashed { &strokes.dashed } else { &strokes.border };
            // SAFETY: plain values on a live target inside BeginDraw.
            unsafe {
                brush.SetColor(&color(line.color));
                target.DrawRoundedRectangle(
                    &rounded(path, line.radius / scale),
                    brush,
                    line.width / scale,
                    style,
                );
            }
        }
    }

    fn text(&self, text: &display::Text) {
        let Some((target, brush)) = self.target() else {
            return;
        };
        let Some((format, metrics)) = self.fonts.face(text.font) else {
            return;
        };
        let units: Vec<u16> = text.text.encode_utf16().collect();
        // The text was cut to fit already, so the box only needs room for it: no wrapping,
        // and nothing clips at its edge.
        let width = text.width + text.font.size;
        // SAFETY: a live factory and format, and a slice that carries its own length.
        let Ok(layout) = (unsafe {
            self.fonts.factory.CreateTextLayout(&units, &format, width, text.line)
        }) else {
            return;
        };
        // One line box of the layout's height, with the baseline where CSS puts it.
        let baseline = draw::baseline(text, metrics, 1.0) - text.y;
        // SAFETY: plain values on a live layout and target inside BeginDraw.
        unsafe {
            if layout
                .SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, text.line, baseline)
                .is_err()
            {
                return;
            }
            brush.SetColor(&color(text.color));
            target.DrawTextLayout(
                Vector2 {
                    X: text.x,
                    Y: text.y,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }

    fn icon(&mut self, icon: &display::Icon) {
        let lines = self.lines(icon.glyph);
        let (Some((target, brush)), Some(strokes)) = (self.target(), self.strokes()) else {
            return;
        };
        let style = match icon.glyph.cap() {
            Cap::Butt => &strokes.butt,
            Cap::Round => &strokes.round,
        };
        let unit = icon.bounds.width / VIEW_BOX;
        let width = icon.glyph.stroke_width();
        // The glyph's own 20-unit coordinates, scaled into its bounds. Strokes scale with it,
        // as the sketch's SVG does.
        let place = Matrix3x2 {
            M11: unit,
            M12: 0.0,
            M21: 0.0,
            M22: unit,
            M31: icon.bounds.x,
            M32: icon.bounds.y,
        };
        // SAFETY: plain values and live resources inside BeginDraw.
        unsafe {
            brush.SetColor(&color(icon.color));
            target.SetTransform(&place);
            if let Some(lines) = &lines {
                target.DrawGeometry(lines, brush, width, style);
            }
            for part in icon.glyph.parts() {
                match *part {
                    Part::Line { .. } => {}
                    Part::Rect {
                        x,
                        y,
                        width: w,
                        height: h,
                        radius,
                    } => target.DrawRoundedRectangle(
                        &rounded(Bounds::new(x, y, w, h), radius),
                        brush,
                        width,
                        style,
                    ),
                    Part::Circle { cx, cy, r } => target.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: cy },
                            radiusX: r,
                            radiusY: r,
                        },
                        brush,
                        width,
                        style,
                    ),
                }
            }
            target.SetTransform(&Matrix3x2::identity());
        }
    }

    /// The glyph's connected lines as one geometry, made on first use and kept while the
    /// factory lives, since a geometry belongs to the factory and outlives any target.
    fn lines(&mut self, glyph: Glyph) -> Option<ID2D1PathGeometry> {
        let graphics = self.graphics.as_mut()?;
        if let Some((_, lines)) = graphics.glyphs.iter().find(|(known, _)| *known == glyph) {
            return lines.clone();
        }
        let lines = line_geometry(&graphics.factory, glyph);
        graphics.glyphs.push((glyph, lines.clone()));
        lines
    }

    fn strokes(&self) -> Option<&Strokes> {
        self.graphics.as_ref().map(|graphics| &graphics.strokes)
    }

    /// The preview on this device, made once from the decoded pixels.
    fn preview_bitmap(&mut self) -> Option<ID2D1Bitmap> {
        let pixels = self.preview.clone()?;
        let target = self.target.as_mut()?;
        if target.preview.is_none() {
            let size = D2D_SIZE_U { width: pixels.width, height: pixels.height };
            let properties = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let pitch = pixels.width.checked_mul(4)?;
            if pixels.data.len() < pitch as usize * pixels.height as usize {
                return None;
            }
            // SAFETY: `data` holds `height` rows of `pitch` bytes of premultiplied BGRA, and
            // Direct2D copies them.
            target.preview = unsafe {
                target.target.CreateBitmap(size, Some(pixels.data.as_ptr().cast()), pitch,
                    &properties)
            }
            .ok();
        }
        target.preview.clone()
    }

    /// A tile: its ring, then the sample's gradient, the preview cropped to the tile's middle,
    /// or the plain fill.
    fn tile(&self, tile: &display::Tile, scale: f32, preview: Option<&ID2D1Bitmap>) {
        let Some((target, brush)) = self.target() else {
            return;
        };
        let (ring, ring_radius) = draw::ring(tile.bounds, tile.radius, scale);
        let bounds = draw::to_dips(draw::snap(tile.bounds, scale), scale);
        if tile.fill != display::TileFill::Sample {
            // SAFETY: plain values and live resources inside BeginDraw.
            unsafe {
                brush.SetColor(&color(tile.edge));
                target.FillRoundedRectangle(
                    &rounded(draw::to_dips(ring, scale), ring_radius / scale),
                    brush,
                );
                brush.SetColor(&color(tile.plain));
                target.FillRoundedRectangle(&rounded(bounds, tile.radius), brush);
                if let Some(bitmap) = preview {
                    let size = bitmap.GetSize();
                    let side = bounds.width.min(bounds.height);
                    let fill = side / size.width.min(size.height).max(1.0);
                    let properties = D2D1_BITMAP_BRUSH_PROPERTIES {
                        extendModeX: D2D1_EXTEND_MODE_CLAMP,
                        extendModeY: D2D1_EXTEND_MODE_CLAMP,
                        interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    };
                    if let Ok(image) = target.CreateBitmapBrush(bitmap, Some(&properties), None) {
                        image.SetTransform(&Matrix3x2 {
                            M11: fill,
                            M12: 0.0,
                            M21: 0.0,
                            M22: fill,
                            M31: bounds.x + (bounds.width - size.width * fill) / 2.0,
                            M32: bounds.y + (bounds.height - size.height * fill) / 2.0,
                        });
                        target.FillRoundedRectangle(&rounded(bounds, tile.radius), &image);
                    }
                }
            }
            return;
        }
        let look = draw::placeholder(tile.slot);
        let ((x0, y0), (x1, y1)) = draw::gradient_line(bounds, look.angle);
        let stops = [
            D2D1_GRADIENT_STOP {
                position: look.stop,
                color: color(look.first),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color(look.second),
            },
        ];
        // SAFETY: plain values and live resources inside BeginDraw.
        unsafe {
            brush.SetColor(&color(tile.edge));
            target.FillRoundedRectangle(
                &rounded(draw::to_dips(ring, scale), ring_radius / scale),
                brush,
            );
            // CSS mixes gradient colours in sRGB, which is gamma 2.2 here.
            let Ok(collection) =
                target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            else {
                return;
            };
            let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2 { X: x0, Y: y0 },
                endPoint: Vector2 { X: x1, Y: y1 },
            };
            if let Ok(gradient) = target.CreateLinearGradientBrush(&line, None, &collection) {
                target.FillRoundedRectangle(&rounded(bounds, tile.radius), &gradient);
            }
        }
    }
}

fn make_target(factory: &ID2D1Factory, hwnd: HWND, size: D2D_SIZE_U) -> Option<Target> {
    let properties = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        // Premultiplied alpha, so a clear to transparent black lets the backdrop show and the
        // sketch's translucent fills blend with it.
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        // Set from the window on every paint.
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: size,
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    // SAFETY: both property structs are filled, and `hwnd` is a live window.
    let target = unsafe { factory.CreateHwndRenderTarget(&properties, &window) }.ok()?;
    // SAFETY: a live target and a plain colour.
    let brush = unsafe { target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None) }.ok()?;
    Some(Target {
        target,
        brush,
        size,
        drawn: false,
        preview: None,
    })
}

fn stroke_style(
    factory: &ID2D1Factory,
    cap: D2D1_CAP_STYLE,
    join: D2D1_LINE_JOIN,
    dashed: bool,
) -> Option<ID2D1StrokeStyle> {
    let properties = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: cap,
        endCap: cap,
        dashCap: cap,
        lineJoin: join,
        miterLimit: 10.0,
        dashStyle: if dashed { D2D1_DASH_STYLE_CUSTOM } else { D2D1_DASH_STYLE_SOLID },
        dashOffset: 0.0,
    };
    // Custom dashes are in line widths, as `draw::DASH` is.
    let dashes = dashed.then_some(&draw::DASH[..]);
    // SAFETY: the properties are filled, and the dashes slice carries its own length.
    unsafe { factory.CreateStrokeStyle(&properties, dashes) }.ok()
}

/// Every `Part::Line` of `glyph` as one figure each, in viewBox units.
fn line_geometry(factory: &ID2D1Factory, glyph: Glyph) -> Option<ID2D1PathGeometry> {
    // SAFETY: a live factory.
    let geometry = unsafe { factory.CreatePathGeometry() }.ok()?;
    // SAFETY: a new geometry, opened once.
    let sink = unsafe { geometry.Open() }.ok()?;
    let mut any = false;
    for part in glyph.parts() {
        let Part::Line { points, closed } = *part else {
            continue;
        };
        let Some((&(x, y), rest)) = points.split_first() else {
            continue;
        };
        let rest: Vec<Vector2> = rest.iter().map(|&(x, y)| Vector2 { X: x, Y: y }).collect();
        let end = if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN };
        // SAFETY: an open sink and a slice that carries its own length.
        unsafe {
            sink.BeginFigure(Vector2 { X: x, Y: y }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&rest);
            sink.EndFigure(end);
        }
        any = true;
    }
    // SAFETY: the sink this geometry opened, closed once.
    unsafe { sink.Close() }.ok()?;
    any.then_some(geometry)
}

fn rounded(bounds: Bounds, radius: f32) -> D2D1_ROUNDED_RECT {
    let radius = radius.min(bounds.width / 2.0).min(bounds.height / 2.0).max(0.0);
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: bounds.x,
            top: bounds.y,
            right: bounds.right(),
            bottom: bounds.bottom(),
        },
        radiusX: radius,
        radiusY: radius,
    }
}

/// A display colour as Direct2D takes it: straight alpha, 0 to 1.
fn color(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(c.r) / 255.0,
        g: f32::from(c.g) / 255.0,
        b: f32::from(c.b) / 255.0,
        a: f32::from(c.a) / 255.0,
    }
}

/// One text format per size and weight, with the font's metrics for the baseline.
struct Face {
    font: Font,
    format: IDWriteTextFormat,
    metrics: Metrics,
}

/// DirectWrite's side: the family the system has, and the formats made so far. The panel uses
/// a handful of sizes and weights, so the list stays short.
struct Fonts {
    factory: IDWriteFactory,
    collection: IDWriteFontCollection,
    family: Vec<u16>,
    locale: Vec<u16>,
    faces: RefCell<Vec<Face>>,
}

impl Fonts {
    fn new(language: Language) -> Option<Fonts> {
        // SAFETY: a documented factory type.
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let mut collection = None;
        // SAFETY: a valid out pointer.
        unsafe { factory.GetSystemFontCollection(&mut collection, false) }.ok()?;
        let collection = collection?;
        let family = FAMILIES
            .iter()
            .map(|name| wide(name))
            .find(|name| find_family(&collection, name).is_some())
            .unwrap_or_else(|| wide(FAMILIES[1]));
        let locale = wide(match language {
            Language::Tr => "tr-TR",
            Language::En => "en-US",
        });
        Some(Fonts {
            factory,
            collection,
            family,
            locale,
            faces: RefCell::new(Vec::new()),
        })
    }

    /// The format and metrics for `font`, made on first use. They are copied out, so no
    /// borrow of the cache outlives the call.
    fn face(&self, font: Font) -> Option<(IDWriteTextFormat, Metrics)> {
        let mut faces = self.faces.try_borrow_mut().ok()?;
        let index = match faces.iter().position(|face| face.font == font) {
            Some(index) => index,
            None => {
                faces.push(self.make_face(font)?);
                faces.len() - 1
            }
        };
        let face = &faces[index];
        Some((face.format.clone(), face.metrics))
    }

    fn make_face(&self, font: Font) -> Option<Face> {
        let weight = DWRITE_FONT_WEIGHT(i32::from(font.weight.value()));
        // SAFETY: NUL-terminated names and a live collection.
        let format = unsafe {
            self.factory.CreateTextFormat(
                PCWSTR(self.family.as_ptr()),
                &self.collection,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font.size,
                PCWSTR(self.locale.as_ptr()),
            )
        }
        .ok()?;
        // SAFETY: a live format.
        unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) }.ok()?;
        Some(Face {
            font,
            format,
            metrics: self.metrics(font.weight).unwrap_or(FALLBACK_METRICS),
        })
    }

    /// The ascent and descent of the face DirectWrite picks for `weight`.
    fn metrics(&self, weight: Weight) -> Option<Metrics> {
        let index = find_family(&self.collection, &self.family)?;
        // SAFETY: an index the collection gave, and plain values.
        let font = unsafe {
            self.collection.GetFontFamily(index).ok()?.GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT(i32::from(weight.value())),
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )
        }
        .ok()?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        // SAFETY: a valid out pointer.
        unsafe { font.GetMetrics(&mut metrics) };
        (metrics.designUnitsPerEm != 0).then(|| Metrics {
            ascent: f32::from(metrics.ascent),
            descent: f32::from(metrics.descent),
            units_per_em: f32::from(metrics.designUnitsPerEm),
        })
    }

    fn layout(&self, text: &str, font: Font) -> Option<IDWriteTextLayout> {
        let (format, _) = self.face(font)?;
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: a live factory and format, and a slice that carries its own length.
        unsafe { self.factory.CreateTextLayout(&units, &format, LAYOUT_LIMIT, LAYOUT_LIMIT) }.ok()
    }
}

impl Measure for Fonts {
    fn width(&self, text: &str, font: Font) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let Some(layout) = self.layout(text, font) else {
            return rough_width(text, font);
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: a live layout and a valid out pointer.
        match unsafe { layout.GetMetrics(&mut metrics) } {
            Ok(()) => metrics.widthIncludingTrailingWhitespace,
            Err(_) => rough_width(text, font),
        }
    }
}

/// A width for when DirectWrite has none: about half an em per character.
fn rough_width(text: &str, font: Font) -> f32 {
    let drawn = text.chars().filter(|c| !osprey_ui::display::is_format_control(*c)).count();
    drawn as f32 * font.size * 0.55
}

/// Layout's widths for when no renderer exists at all, so the panel still gets a size.
pub struct Rough;

impl Measure for Rough {
    fn width(&self, text: &str, font: Font) -> f32 {
        rough_width(text, font)
    }
}

fn find_family(collection: &IDWriteFontCollection, name: &[u16]) -> Option<u32> {
    let mut index = 0;
    let mut exists = BOOL::default();
    // SAFETY: a NUL-terminated name and valid out pointers.
    unsafe { collection.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists) }.ok()?;
    exists.as_bool().then_some(index)
}

/// `text` as a NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
