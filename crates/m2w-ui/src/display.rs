//! The display list: what a panel draws, as plain rectangles, text and icons in DIPs, with every
//! colour and position already worked out. `panel::layout` builds one, Direct2D draws it on
//! Windows, and `tools/render-panel` rasterizes it to PNG on this Mac.
//!
//! Units are device-independent pixels from the panel's top left corner. A drawer multiplies by
//! its scale, and snaps rectangle edges to whole device pixels, as a browser does, so a 1-DIP
//! line stays one sharp line.

use crate::control::{ControlId, Node};
use crate::glyph::Glyph;

/// A colour as red, green, blue and straight alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    /// A CSS `rgba()` alpha, 0 to 1.
    pub fn rgba(r: u8, g: u8, b: u8, alpha: f32) -> Color {
        Color {
            r,
            g,
            b,
            a: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }

    /// This colour with red, green and blue times `factor`, as CSS `filter: brightness()`.
    pub fn brightened(self, factor: f32) -> Color {
        let channel = |value: u8| (f32::from(value) * factor).round().clamp(0.0, 255.0) as u8;
        Color {
            r: channel(self.r),
            g: channel(self.g),
            b: channel(self.b),
            a: self.a,
        }
    }

    /// This colour at `share` of its own alpha, as `color-mix(in srgb, c share, transparent)`.
    pub fn faded(self, share: f32) -> Color {
        Color {
            a: (f32::from(self.a) * share.clamp(0.0, 1.0)).round() as u8,
            ..self
        }
    }
}

/// A rectangle in DIPs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Bounds {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Bounds {
        Bounds {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center_y(self) -> f32 {
        self.y + self.height / 2.0
    }

    pub fn center_x(self) -> f32 {
        self.x + self.width / 2.0
    }

    /// Whether the point is inside. The right and bottom edges belong to the next box.
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// These bounds grown by `by` on every side.
    pub fn outset(self, by: f32) -> Bounds {
        Bounds::new(self.x - by, self.y - by, self.width + 2.0 * by, self.height + 2.0 * by)
    }
}

/// The sketch uses three weights. A drawer picks the nearest face it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
}

impl Weight {
    /// The CSS and `DWRITE_FONT_WEIGHT` number.
    pub fn value(self) -> u16 {
        match self {
            Weight::Regular => 400,
            Weight::Medium => 500,
            Weight::Semibold => 600,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    /// The em size in DIPs.
    pub size: f32,
    pub weight: Weight,
}

/// Text widths come from the drawer's own fonts: DirectWrite on Windows, the PNG tool's font
/// reader on this Mac, and a fixed width per character in tests.
pub trait Measure {
    /// The advance width of `text` on one line, in DIPs.
    fn width(&self, text: &str, font: Font) -> f32;
}

/// Format characters that a shaper draws nothing for and gives no width: the bidirectional
/// marks, embeddings and isolates that `PeerText::isolated` puts around a name, the zero-width
/// space and joiners, and the byte order mark. DirectWrite treats them so; a drawer or measure
/// that maps characters to glyphs one by one must skip them, or it draws a missing-glyph box.
pub fn is_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

/// A rectangle's outline, drawn inside its bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub width: f32,
    pub color: Color,
    pub dashed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub bounds: Bounds,
    /// Corner radius. Half the smaller side makes a circle or a pill.
    pub radius: f32,
    pub fill: Option<Color>,
    pub stroke: Option<Stroke>,
}

/// One line of text, already cut to fit. It starts at `x`, and its line box runs from `y` for
/// `line` DIPs. The drawer centres the font's ascent plus descent in that box, as CSS does with
/// `line-height`, so the baseline follows from the font, not from the layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub x: f32,
    pub y: f32,
    pub line: f32,
    /// The measured width, which layout used to place it.
    pub width: f32,
    pub font: Font,
    pub color: Color,
    pub text: String,
}

/// A glyph from the sketch's 20-unit icons, stroked in `color` and scaled to `bounds`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Icon {
    pub glyph: Glyph,
    pub bounds: Bounds,
    pub color: Color,
}

/// What fills a preview tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileFill {
    /// The sketch's stand-in gradient for `slot`, for the samples.
    Sample,
    /// The Ask's one preview image, cropped to the tile's middle. The drawer holds the image;
    /// one without it draws `Plain`.
    Preview,
    /// The panel colour under the control fill, for an Ask with no preview. A glyph of the
    /// kind may follow as its own icon.
    Plain,
}

/// One of an Ask's preview tiles, back to front.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub bounds: Bounds,
    pub radius: f32,
    pub slot: u8,
    /// The thin ring around each tile, the sketch's `0 0 0 1px var(--panel-edge)`.
    pub edge: Color,
    pub fill: TileFill,
    /// The control fill over the panel colour, for `Plain`.
    pub plain: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Shape(Shape),
    Text(Text),
    Icon(Icon),
    Tile(Tile),
}

/// One panel's content, in drawing order. The panel's own fill, edge and corners are the
/// system backdrop's on Windows, so they are not in the list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayList {
    pub width: f32,
    pub height: f32,
    pub items: Vec<Item>,
    /// What assistive technology reads, in reading order: every control with its role and name,
    /// and the text around them. Hit testing and the focus ring use the same bounds.
    pub nodes: Vec<Node>,
}

impl DisplayList {
    /// Every control on show, in reading order, which is also the focus order.
    pub fn controls(&self) -> impl Iterator<Item = (ControlId, &Node)> {
        self.nodes.iter().filter_map(|node| node.control.map(|id| (id, node)))
    }

    /// The control on show with `id`.
    pub fn control(&self, id: ControlId) -> Option<&Node> {
        self.controls().find(|(known, _)| *known == id).map(|(_, node)| node)
    }

    /// The control under a point in DIPs.
    pub fn control_at(&self, x: f32, y: f32) -> Option<ControlId> {
        self.controls()
            .find(|(_, node)| node.bounds.contains(x, y))
            .map(|(id, _)| id)
    }

    /// Every text, in drawing order.
    pub fn texts(&self) -> impl Iterator<Item = &Text> {
        self.items.iter().filter_map(|item| match item {
            Item::Text(text) => Some(text),
            _ => None,
        })
    }

    /// The text item that reads `text`, if any.
    pub fn text(&self, text: &str) -> Option<&Text> {
        self.texts().find(|item| item.text == text)
    }

    pub fn shapes(&self) -> impl Iterator<Item = &Shape> {
        self.items.iter().filter_map(|item| match item {
            Item::Shape(shape) => Some(shape),
            _ => None,
        })
    }

    pub fn icons(&self) -> impl Iterator<Item = &Icon> {
        self.items.iter().filter_map(|item| match item {
            Item::Icon(icon) => Some(icon),
            _ => None,
        })
    }

    pub fn tiles(&self) -> impl Iterator<Item = &Tile> {
        self.items.iter().filter_map(|item| match item {
            Item::Tile(tile) => Some(tile),
            _ => None,
        })
    }
}
