//! The panel's icons from `docs/ui-sketch.html`, as strokes in its 20-unit viewBox, so Direct2D
//! and the PNG tool stroke the same data. Joins are round in every icon, as the sketch draws
//! them or as only straight segments meet.

/// One part of an icon, in viewBox units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// Connected points. `closed` joins the last back to the first.
    Line {
        points: &'static [(f32, f32)],
        closed: bool,
    },
    /// A rounded rectangle outline.
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
    },
    Circle { cx: f32, cy: f32, r: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    Butt,
    Round,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Glyph {
    Desktop,
    Laptop,
    Plus,
    Gear,
    File,
    Clipboard,
    Check,
    Warning,
    /// The kinds an Ask's tile shows when it has no preview, from macOS's `Icons.swift`.
    Folder,
    Text,
    Link,
    /// The settings view's Back and a paired device's Remove, from macOS's `Icons.swift`.
    Back,
    Close,
    /// A paired device's Rename, from macOS's `Icons.swift`.
    Pencil,
    /// The head's light and dark switch: the sketch's first gear, which read as brightness.
    Sun,
}

/// The sketch's viewBox side.
pub const VIEW_BOX: f32 = 20.0;

impl Glyph {
    pub const ALL: [Glyph; 15] = [
        Glyph::Desktop,
        Glyph::Laptop,
        Glyph::Plus,
        Glyph::Gear,
        Glyph::File,
        Glyph::Clipboard,
        Glyph::Check,
        Glyph::Warning,
        Glyph::Folder,
        Glyph::Text,
        Glyph::Link,
        Glyph::Back,
        Glyph::Close,
        Glyph::Pencil,
        Glyph::Sun,
    ];

    /// The sketch's `stroke-width`, in viewBox units.
    pub fn stroke_width(self) -> f32 {
        match self {
            Glyph::Plus => 1.6,
            Glyph::Check => 2.0,
            Glyph::Warning => 1.8,
            _ => 1.5,
        }
    }

    /// The sketch's `stroke-linecap`. The file and clipboard set none, so they get SVG's butt.
    pub fn cap(self) -> Cap {
        match self {
            Glyph::File | Glyph::Clipboard => Cap::Butt,
            _ => Cap::Round,
        }
    }

    pub fn parts(self) -> &'static [Part] {
        match self {
            // rect 2.5,3.5 15x10 rx1.5; M7.5 16.5h5M10 13.5v3
            Glyph::Desktop => &[
                Part::Rect {
                    x: 2.5,
                    y: 3.5,
                    width: 15.0,
                    height: 10.0,
                    radius: 1.5,
                },
                Part::Line {
                    points: &[(7.5, 16.5), (12.5, 16.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(10.0, 13.5), (10.0, 16.5)],
                    closed: false,
                },
            ],
            // rect 4,4.5 12x8.5 rx1.5; M2 15.5h16
            Glyph::Laptop => &[
                Part::Rect {
                    x: 4.0,
                    y: 4.5,
                    width: 12.0,
                    height: 8.5,
                    radius: 1.5,
                },
                Part::Line {
                    points: &[(2.0, 15.5), (18.0, 15.5)],
                    closed: false,
                },
            ],
            // M10 4.5v11M4.5 10h11
            Glyph::Plus => &[
                Part::Line {
                    points: &[(10.0, 4.5), (10.0, 15.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(4.5, 10.0), (15.5, 10.0)],
                    closed: false,
                },
            ],
            // circle 10,10 r2.5 and a cog with eight teeth, which the sketch's spoked gear did
            // not read as: people took it for a brightness control. `Icons.swift` holds the same.
            Glyph::Gear => &[
                Part::Circle {
                    cx: 10.0,
                    cy: 10.0,
                    r: 2.5,
                },
                Part::Line {
                    points: &[
                        (8.62, 4.47), (8.81, 2.49), (11.19, 2.49), (11.38, 4.47),
                        (12.94, 5.11), (14.47, 3.85), (16.15, 5.53), (14.89, 7.06),
                        (15.53, 8.62), (17.51, 8.81), (17.51, 11.19), (15.53, 11.38),
                        (14.89, 12.94), (16.15, 14.47), (14.47, 16.15), (12.94, 14.89),
                        (11.38, 15.53), (11.19, 17.51), (8.81, 17.51), (8.62, 15.53),
                        (7.06, 14.89), (5.53, 16.15), (3.85, 14.47), (5.11, 12.94),
                        (4.47, 11.38), (2.49, 11.19), (2.49, 8.81), (4.47, 8.62),
                        (5.11, 7.06), (3.85, 5.53), (5.53, 3.85), (7.06, 5.11),
                    ],
                    closed: true,
                },
            ],
            // M5.5 2.5h6l3 3v12h-9z; M11.5 2.5v3h3
            Glyph::File => &[
                Part::Line {
                    points: &[(5.5, 2.5), (11.5, 2.5), (14.5, 5.5), (14.5, 17.5), (5.5, 17.5)],
                    closed: true,
                },
                Part::Line {
                    points: &[(11.5, 2.5), (11.5, 5.5), (14.5, 5.5)],
                    closed: false,
                },
            ],
            // rect 4.5,4 11x13.5 rx1.5; M7.5 4V2.5h5V4
            Glyph::Clipboard => &[
                Part::Rect {
                    x: 4.5,
                    y: 4.0,
                    width: 11.0,
                    height: 13.5,
                    radius: 1.5,
                },
                Part::Line {
                    points: &[(7.5, 4.0), (7.5, 2.5), (12.5, 2.5), (12.5, 4.0)],
                    closed: false,
                },
            ],
            // M4.5 10.5l3.5 3.5 7.5-8
            Glyph::Check => &[Part::Line {
                points: &[(4.5, 10.5), (8.0, 14.0), (15.5, 6.0)],
                closed: false,
            }],
            // M2.5 5h5.5l2 2.5h7.5v8h-15z
            Glyph::Folder => &[Part::Line {
                points: &[(2.5, 5.0), (8.0, 5.0), (10.0, 7.5), (17.5, 7.5), (17.5, 15.5),
                    (2.5, 15.5)],
                closed: true,
            }],
            // M4 5.5h12M4 10h12M4 14.5h7
            Glyph::Text => &[
                Part::Line {
                    points: &[(4.0, 5.5), (16.0, 5.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(4.0, 10.0), (16.0, 10.0)],
                    closed: false,
                },
                Part::Line {
                    points: &[(4.0, 14.5), (11.0, 14.5)],
                    closed: false,
                },
            ],
            // Two links of a chain: rect 2.5,7 8.5x6 rx3 and rect 9,7 8.5x6 rx3.
            Glyph::Link => &[
                Part::Rect {
                    x: 2.5,
                    y: 7.0,
                    width: 8.5,
                    height: 6.0,
                    radius: 3.0,
                },
                Part::Rect {
                    x: 9.0,
                    y: 7.0,
                    width: 8.5,
                    height: 6.0,
                    radius: 3.0,
                },
            ],
            // M12.5 4.5L7 10l5.5 5.5
            Glyph::Back => &[Part::Line {
                points: &[(12.5, 4.5), (7.0, 10.0), (12.5, 15.5)],
                closed: false,
            }],
            // M5.5 5.5l9 9M14.5 5.5l-9 9
            // circle 10,10 r2.5; eight spokes
            Glyph::Sun => &[
                Part::Circle {
                    cx: 10.0,
                    cy: 10.0,
                    r: 2.5,
                },
                Part::Line {
                    points: &[(10.0, 2.5), (10.0, 4.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(10.0, 15.5), (10.0, 17.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(2.5, 10.0), (4.5, 10.0)],
                    closed: false,
                },
                Part::Line {
                    points: &[(15.5, 10.0), (17.5, 10.0)],
                    closed: false,
                },
                Part::Line {
                    points: &[(4.7, 4.7), (6.1, 6.1)],
                    closed: false,
                },
                Part::Line {
                    points: &[(13.9, 13.9), (15.3, 15.3)],
                    closed: false,
                },
                Part::Line {
                    points: &[(4.7, 15.3), (6.1, 13.9)],
                    closed: false,
                },
                Part::Line {
                    points: &[(13.9, 6.1), (15.3, 4.7)],
                    closed: false,
                },
            ],
            Glyph::Pencil => &[
                Part::Line {
                    points: &[(4.0, 16.0), (4.6, 12.9), (12.6, 4.9), (15.1, 7.4), (7.1, 15.4)],
                    closed: true,
                },
                Part::Line {
                    points: &[(10.9, 6.6), (13.4, 9.1)],
                    closed: false,
                },
            ],
            Glyph::Close => &[
                Part::Line {
                    points: &[(5.5, 5.5), (14.5, 14.5)],
                    closed: false,
                },
                Part::Line {
                    points: &[(14.5, 5.5), (5.5, 14.5)],
                    closed: false,
                },
            ],
            // M10 5v6M10 14.5v.01: the second is a dot drawn by its round cap.
            Glyph::Warning => &[
                Part::Line {
                    points: &[(10.0, 5.0), (10.0, 11.0)],
                    closed: false,
                },
                Part::Line {
                    points: &[(10.0, 14.5), (10.0, 14.51)],
                    closed: false,
                },
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_stays_inside_the_view_box() {
        for glyph in Glyph::ALL {
            let reach = glyph.stroke_width() / 2.0;
            for part in glyph.parts() {
                let (left, top, right, bottom) = match *part {
                    Part::Line { points, .. } => points.iter().fold(
                        (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
                        |(l, t, r, b), &(x, y)| (l.min(x), t.min(y), r.max(x), b.max(y)),
                    ),
                    Part::Rect {
                        x,
                        y,
                        width,
                        height,
                        ..
                    } => (x, y, x + width, y + height),
                    Part::Circle { cx, cy, r } => (cx - r, cy - r, cx + r, cy + r),
                };
                assert!(left - reach >= 0.0 && top - reach >= 0.0, "{glyph:?}");
                assert!(right + reach <= VIEW_BOX && bottom + reach <= VIEW_BOX, "{glyph:?}");
            }
        }
    }

    #[test]
    fn caps_follow_the_sketch() {
        assert_eq!(Glyph::File.cap(), Cap::Butt);
        assert_eq!(Glyph::Clipboard.cap(), Cap::Butt);
        assert_eq!(Glyph::Warning.cap(), Cap::Round);
        assert_eq!(Glyph::Check.stroke_width(), 2.0);
    }
}
